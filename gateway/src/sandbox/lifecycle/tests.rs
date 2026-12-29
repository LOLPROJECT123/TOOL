//! Background commands through the real router (auth middleware included)
//! with real owner and agent tokens. Each guard has a test that fails when
//! the guard is removed (mutation table in the PR description).

use super::*;
use axum::body::Body;
use axum::http::Request;
use std::sync::atomic::AtomicU32;
use std::sync::{OnceLock, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootBGlifecycletoken0123456789abcdef0123";

struct Env {
    db: Database,
    app: Router,
    mgr: BgProcessManager,
    _dir: tempfile::TempDir,
}

/// Router tests that never run a program label this thread as sandboxed on
/// hosts without an OS sandbox, so the identity guards are tested
/// everywhere. A labelled-but-unsandboxed host still never runs anything:
/// `require_confinement` refuses the fallback tier.
fn label_sandboxed() {
    if !active_sandbox_tier().filesystem_confined {
        let mut t = crate::sandbox::fallback_tier_for_test();
        t.filesystem_confined = true;
        crate::sandbox::set_tier_override_for_test(Some(t));
    }
}

/// True when this host's real OS sandbox works (bubblewrap that can create
/// a sandbox, Seatbelt, AppContainer). Otherwise a loud SKIPPED line, or a
/// panic when CI requires the sandbox (HARNESS_REQUIRE_SANDBOX=1).
fn real_sandbox() -> bool {
    crate::sandbox::real_sandbox_or_skip("sandbox::lifecycle::tests")
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data_dir.clone();
    cfg.db_path = data_dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    let mgr = BgProcessManager::new();
    let state = crate::api::AppState {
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
        bg_procs: mgr.clone(),
    };
    let db = state.db.clone();
    Env { _dir: dir, db, app: crate::api::build_router(state), mgr }
}

async fn call(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, Value, String) {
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
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null), text)
}

fn session(e: &Env) -> String {
    e.db.create_session("bg", "local_only", "m", "ollama", "balanced", "plain", "llamacpp_local").unwrap().id
}

async fn agent(e: &Env, session: &str, caps: &[&str], max_mode: &str) -> String {
    agent_named(e, "coder", session, caps, max_mode).await
}

async fn agent_named(e: &Env, agent_id: &str, session: &str, caps: &[&str], max_mode: &str) -> String {
    let (st, v, body) = call(
        &e.app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({ "agent_id": agent_id, "session_id": session, "caps": caps, "max_sandbox_mode": max_mode })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    v["token"].as_str().unwrap().to_string()
}

fn pending_code(db: &Database, approval_id: &str) -> String {
    db.list_approvals().unwrap().into_iter().find(|a| a["id"] == approval_id).unwrap()["code"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn owner_approve(e: &Env, approval_id: &str) {
    let code = pending_code(&e.db, approval_id);
    let (st, _, body) =
        call(&e.app, "POST", &format!("/api/approvals/{}/decide", code), Some(ROOT), Some(json!({ "decision": "approved" }))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
}

/// A command that prints and exits, and is not on the read-only allowlist
/// (`is_safe_readonly_command`), so it needs the owner's approval in
/// workspace_write. (`echo` is on that list: it started without approval,
/// which is why the first Linux/macOS CI run failed these tests.)
fn quick_argv() -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec!["hostname".into()]
    } else {
        vec!["printf".into(), "bg-ok".into()]
    }
}

/// Added to a marker to make the Unix sleep length. A range of its own, so that
/// no sleep of another test module is counted here.
const SLEEP_BASE: u32 = 1_880_000;

/// A command that runs until stopped. `marker` (the sleep length) is
/// unique per test, so the process can be found by its command line.
fn long_argv(marker: u32) -> Vec<String> {
    if cfg!(target_os = "windows") {
        ["powershell", "-NoProfile", "-NonInteractive", "-Command", "Start-Sleep", "-Seconds"]
            .iter()
            .map(|s| s.to_string())
            .chain(std::iter::once(marker.to_string()))
            .collect()
    } else {
        // Unique per test (found with pgrep); the 120 s timeout still applies.
        vec!["sleep".into(), format!("{}", SLEEP_BASE + marker)]
    }
}

/// Live processes running `sleep <SLEEP_BASE + marker>` (pgrep -f). Under
/// bwrap this also counts bwrap itself, whose command line names the sleep.
#[cfg(unix)]
fn count_sleepers_with(marker: u32) -> usize {
    let out = std::process::Command::new("pgrep")
        .args(["-f", &format!("sleep {}", SLEEP_BASE + marker)])
        .output()
        .expect("pgrep is needed for the stop evidence");
    assert!(matches!(out.status.code(), Some(0) | Some(1)), "pgrep failed: {:?}", out.status);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).count()
}

fn spawn_body(session: &str, argv: &[String], mode: &str) -> Value {
    json!({ "session_id": session, "argv": argv, "sandbox_mode": mode, "approval_policy": "granular", "timeout_secs": 120 })
}

/// Spawn as the owner through the approval flow (pending -> approved by id).
async fn owner_spawn(e: &Env, session: &str, argv: &[String]) -> Value {
    let body = spawn_body(session, argv, "workspace_write");
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "{text}");
    let id = v["approval"]["id"].as_str().unwrap().to_string();
    owner_approve(e, &id).await;
    let mut body = body;
    body["approval_id"] = json!(id);
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    v
}

/// A background command's arguments reach cmd's own `mkdir` as the list that
/// was approved: one folder for each.
#[cfg(target_os = "windows")]
#[tokio::test]
async fn a_background_mkdir_makes_the_folders_it_was_given() {
    if !real_sandbox() {
        return;
    }
    let e = env();
    let s = session(&e);
    let argv: Vec<String> = ["mkdir", "a b", "c,d", "e;f", "g=h"].iter().map(|a| a.to_string()).collect();
    let v = owner_spawn(&e, &s, &argv).await;
    let id = v["command"]["id"].as_str().unwrap().to_string();
    let done = wait_state(&e, ROOT, &id, &["exited", "failed"], 60).await;
    assert_eq!((done["state"].as_str(), done["exit_code"].as_i64()), (Some("exited"), Some(0)), "{done}");
    let mut made: Vec<String> = std::fs::read_dir(e._dir.path().join("workspace"))
        .unwrap()
        .map(|f| f.unwrap())
        .filter(|f| f.file_type().unwrap().is_dir())
        .map(|f| f.file_name().to_string_lossy().into_owned())
        .collect();
    made.sort();
    assert_eq!(made, ["a b", "c,d", "e;f", "g=h"], "{done}");
}

/// A list that could not be run as given is refused before anyone is asked.
#[cfg(target_os = "windows")]
#[tokio::test]
async fn a_list_cmd_cannot_take_asks_for_no_approval() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    for argv in [["mkdir", "nul"], ["mkdir", "a%b"], ["echo", "off"]] {
        let argv: Vec<String> = argv.iter().map(|a| a.to_string()).collect();
        let body = spawn_body(&s, &argv, "workspace_write");
        let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{argv:?}: {text}");
    }
    assert!(e.db.list_approvals().unwrap().is_empty());
}

async fn wait_state(e: &Env, token: &str, id: &str, done: &[&str], secs: u64) -> Value {
    let t = Instant::now();
    loop {
        let (_, v, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(token), None).await;
        if let Some(c) = v["commands"].as_array().and_then(|a| a.iter().find(|c| c["id"] == id)) {
            if done.contains(&c["state"].as_str().unwrap_or("")) {
                return c.clone();
            }
        }
        assert!(t.elapsed() < Duration::from_secs(secs), "{id} did not reach {:?}: {v}", done);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(target_os = "windows")]
fn count_sleepers_with(marker: u32) -> usize {
    let script = format!(
        "@(Get-CimInstance Win32_Process -Filter \"Name='powershell.exe'\" | Where-Object {{ $_.ProcessId -ne $PID -and $_.CommandLine -like '*-Seconds {}' }}).Count",
        marker
    );
    let out = std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]).output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(usize::MAX)
}

/// Four digits (1000..=8999, `pgrep` finds the number without an end anchor),
/// never the same twice in one test process: tests side by side count processes
/// over the whole computer by this value.
fn marker() -> u32 {
    static START: OnceLock<u32> = OnceLock::new();
    static GIVEN: AtomicU32 = AtomicU32::new(0);
    let start = *START.get_or_init(|| (uuid::Uuid::new_v4().as_u128() % 8000) as u32);
    let i = GIVEN.fetch_add(1, Ordering::Relaxed);
    assert!(i < 8000, "this test process has used all 8000 markers");
    1000 + (start + i) % 8000
}

#[test]
fn markers_are_never_given_twice() {
    // Far more than enough for a random draw to repeat, and a small part of
    // the range, which the other tests share.
    let threads: Vec<_> = (0..6).map(|_| std::thread::spawn(|| (0..100).map(|_| marker()).collect::<Vec<u32>>())).collect();
    let mut given: Vec<u32> = threads.into_iter().flat_map(|t| t.join().unwrap()).collect();
    assert!(given.iter().all(|m| (1000..=8999).contains(m)), "{given:?}");
    given.sort_unstable();
    given.dedup();
    assert_eq!(given.len(), 600, "a marker was given twice");
}

/// Agents cannot send approval codes (403, nothing pending is consumed),
/// and neither can the owner on this route.
#[tokio::test]
async fn approval_codes_are_refused() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "workspace_write").await;
    let mut body = spawn_body(&s, &quick_argv(), "workspace_write");
    body["approval_code"] = json!("ABC123");
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(body.clone())).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{text}");
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(body)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{text}");
    assert!(e.db.list_journal().unwrap().is_empty());
}

/// Session, actor and trust come from the token: a different session is
/// 403; a body claiming to be the owner/user is recorded as the agent; an
/// unknown session is 404 for the owner.
#[tokio::test]
async fn identity_fields_are_server_derived() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let other = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "workspace_write").await;

    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&other, &quick_argv(), "workspace_write"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{text}");

    let mut forged = spawn_body(&s, &quick_argv(), "workspace_write");
    forged["actor"] = json!("owner");
    forged["source_trust"] = json!("user");
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(forged)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "{text}");
    let code = pending_code(&e.db, v["approval"]["id"].as_str().unwrap());
    assert!(!text.contains(&code), "approval code returned to the agent");
    let audit = e.db.list_audit_log().unwrap();
    let row = audit.iter().find(|a| a["tool_name"] == BG_TOOL).expect("audit row");
    assert_eq!(row["actor"], "agent:coder", "{row}");

    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(spawn_body("no-such-session", &quick_argv(), "workspace_write"))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{text}");
}

/// An untrusted marking is kept (stricter), so the request is blocked.
#[tokio::test]
async fn untrusted_marking_blocks() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let mut body = spawn_body(&s, &quick_argv(), "workspace_write");
    body["source_trust"] = json!("untrusted_web");
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "blocked_prompt_injection", "{text}");
}

/// The agent's sandbox-mode ceiling applies: read_only agent asking for
/// workspace_write gets read_only, where a non-read-only command is refused.
#[tokio::test]
async fn sandbox_mode_is_clamped_for_agents() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "read_only").await;
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&s, &long_argv(1), "workspace_write"))).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "blocked_policy", "{text}");
    assert!(e.mgr.list(None).is_empty());
}

/// Workspace escapes in arguments are refused before any approval exists.
#[tokio::test]
async fn escaping_arguments_are_refused() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    for argv in [vec!["hostname", "../secret.txt"], vec!["hostname", "-f../x"], vec!["hostname", "a\nb"], vec![""]] {
        let argv: Vec<String> = argv.into_iter().map(String::from).collect();
        let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(spawn_body(&s, &argv, "workspace_write"))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{argv:?}: {text}");
    }
    let mut body = spawn_body(&s, &quick_argv(), "workspace_write");
    body["env"] = json!({ "PATH": "C:\\evil" });
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(body)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{text}");
    assert!(e.db.list_approvals().unwrap().is_empty());
}

/// `/api/sandbox/exec` does not run `shell_bg` (it is not an exec tool).
#[tokio::test]
async fn shell_bg_is_not_an_exec_tool() {
    assert!(!crate::sandbox::EXEC_TOOLS.contains(&BG_TOOL));
}

/// Per-session cap is checked and the slot inserted under one lock: many
/// concurrent reservations never exceed the cap.
#[test]
fn reservations_never_exceed_the_cap() {
    let mgr = BgProcessManager::new();
    let ok = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let threads: Vec<_> = (0..32)
        .map(|i| {
            let mgr = mgr.clone();
            let ok = ok.clone();
            std::thread::spawn(move || {
                let v = BgView {
                    id: format!("bg-{}", i),
                    session_id: "s".into(),
                    argv: vec![],
                    state: BgState::Starting,
                    exit_code: None,
                    stdout: String::new(),
                    stderr: String::new(),
                    started_at: String::new(),
                    finished_at: None,
                    timeout_secs: 1,
                    sandbox_mode: SandboxMode::ReadOnly,
                    actor: "owner".into(),
                    gatelog_run_id: String::new(),
                    gatelog_step: None,
                    outcome_recorded: None,
                    reason: String::new(),
                    network: "none",
            principal_id: None,
            stopped_by: None,
                };
                if mgr.reserve(v, vec![], Arc::new(AtomicBool::new(false)), OutputTail::new(16)).is_ok() {
                    ok.fetch_add(1, Ordering::SeqCst);
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    assert_eq!(ok.load(Ordering::SeqCst), MAX_BG_PER_SESSION);
}

/// Finished commands are evicted beyond the per-session limit.
#[test]
fn finished_commands_are_evicted() {
    let mgr = BgProcessManager::new();
    for i in 0..(MAX_FINISHED_PER_SESSION + 5) {
        let v = BgView {
            id: format!("bg-{}", i),
            session_id: "s".into(),
            argv: vec![],
            state: BgState::Exited,
            exit_code: Some(0),
            stdout: String::new(),
            stderr: String::new(),
            started_at: format!("{:04}", i),
            finished_at: None,
            timeout_secs: 1,
            sandbox_mode: SandboxMode::ReadOnly,
            actor: "owner".into(),
            gatelog_run_id: String::new(),
            gatelog_step: None,
            outcome_recorded: None,
            reason: String::new(),
            network: "none",
            principal_id: None,
            stopped_by: None,
        };
        lock(&mgr.jobs).insert(
            v.id.clone(),
            Job { view: v, ancestors: vec![], cancel: Arc::new(AtomicBool::new(false)), tail: OutputTail::new(16), finished: Some(Instant::now()) },
        );
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(mgr.list(None).len(), MAX_FINISHED_PER_SESSION);
}

/// One approval id runs one command once; the GateLog row is `done` with
/// that approval; output is readable; a replay of the same id is refused.
#[tokio::test]
async fn approval_id_runs_once_and_gatelog_records_the_outcome() {
    if !real_sandbox() {
        return;
    }
    let e = env();
    let s = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "workspace_write").await;
    let body = spawn_body(&s, &quick_argv(), "workspace_write");
    let (_, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(body.clone())).await;
    assert_eq!(v["status"], "approval_required", "{text}");
    let approval = v["approval"]["id"].as_str().unwrap().to_string();
    // Not approved yet: still pending, nothing runs.
    let mut with_id = body.clone();
    with_id["approval_id"] = json!(approval);
    let (_, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(with_id.clone())).await;
    assert_eq!(v["status"], "approval_required", "{text}");
    owner_approve(&e, &approval).await;
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(with_id.clone())).await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    let id = v["command"]["id"].as_str().unwrap().to_string();
    let done = wait_state(&e, &tok, &id, &["exited", "failed"], 60).await;
    assert_eq!(done["state"], "exited", "{done}");
    assert_eq!(done["exit_code"], 0, "{done}");
    assert!(!done["stdout"].as_str().unwrap().trim().is_empty(), "{done}");
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(with_id)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "replayed approval ran again: {text}");
    let rows: Vec<Value> = e.db.list_journal().unwrap().into_iter().filter(|r| r["tool"] == BG_TOOL).collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["state"], "done");
    assert_eq!(rows[0]["approval_id"], json!(approval));
    assert_eq!(rows[0]["run_id"], json!(format!("session:{}", s)));
    let r: Value = serde_json::from_str(rows[0]["result_json"].as_str().unwrap()).unwrap();
    assert_eq!(r["status"], "exited");
}

/// Guard (#99): a background-command approval is bound to the requesting
/// agent. Agent B in the same chat cannot use, by id, the approval the
/// owner gave agent A: nothing is journalled or run, the approval stays
/// unused, and the approvals list names A as the requester. With an OS
/// sandbox, A can then use it once.
#[tokio::test]
async fn other_agent_in_same_session_cannot_use_the_approval() {
    // Checked before labelling: only a real OS sandbox runs the final step.
    let real = real_sandbox();
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let tok_a = agent_named(&e, "coder", &s, &["sandbox.exec"], "workspace_write").await;
    let tok_b = agent_named(&e, "reviewer", &s, &["sandbox.exec"], "workspace_write").await;
    let body = spawn_body(&s, &quick_argv(), "workspace_write");
    let (_, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok_a), Some(body.clone())).await;
    assert_eq!(v["status"], "approval_required", "{text}");
    let approval = v["approval"]["id"].as_str().unwrap().to_string();
    let row = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == approval).unwrap();
    assert_eq!(row["requested_by"], "agent:coder", "{row}");
    owner_approve(&e, &approval).await;

    let mut with_id = body.clone();
    with_id["approval_id"] = json!(approval);
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok_b), Some(with_id.clone())).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "agent B used agent A's approval: {text}");
    assert!(e.db.list_journal().unwrap().is_empty(), "agent B's request reached GateLog");
    let row = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == approval).unwrap();
    assert!(row["consumed_at"].is_null(), "agent B's attempt used up A's approval: {row}");

    if real {
        let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok_a), Some(with_id)).await;
        assert_eq!(st, StatusCode::CREATED, "agent A could not use its own approval: {text}");
        let id = v["command"]["id"].as_str().unwrap().to_string();
        wait_state(&e, &tok_a, &id, &["exited", "failed"], 60).await;
    }
}

/// Agents see and stop only their own commands (other ids are 404), not
/// another session's and not the owner's in their own session; the owner
/// sees all. Stop only signals: `stopping`, then `stopped` once the process
/// is really gone; GateLog records `failed`/`stopped`.
#[tokio::test]
async fn sessions_are_isolated_and_stop_really_kills() {
    if !real_sandbox() {
        return;
    }
    let e = env();
    let a = session(&e);
    let b = session(&e);
    let tok_a = agent(&e, &a, &["sandbox.exec"], "workspace_write").await;
    let tok_b = agent(&e, &b, &["sandbox.exec"], "workspace_write").await;
    let m = marker();
    let v = agent_spawn(&e, &tok_a, &a, &long_argv(m)).await;
    let id = v["command"]["id"].as_str().unwrap().to_string();
    assert_eq!(v["command"]["state"], "running", "{v}");
    assert!(v["note"].as_str().unwrap().contains("localhost"));
    // The owner's own command in A's chat is not A's.
    let o = owner_spawn(&e, &a, &quick_argv()).await;
    let owner_cmd = o["command"]["id"].as_str().unwrap().to_string();
    wait_state(&e, ROOT, &owner_cmd, &["exited", "failed"], 60).await;
    let (_, list_a, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(&tok_a), None).await;
    assert!(
        list_a["commands"].as_array().unwrap().iter().all(|c| c["id"] != owner_cmd.as_str()),
        "agent A sees the owner's command: {list_a}"
    );
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&tok_a), Some(json!({ "id": owner_cmd }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "agent A could stop the owner's command: {text}");

    let (_, list_b, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(&tok_b), None).await;
    assert!(list_b["commands"].as_array().unwrap().is_empty(), "agent B sees A's command: {list_b}");
    let (_, list_b, _) = call(&e.app, "GET", &format!("/api/sandbox/bg?session_id={}", a), Some(&tok_b), None).await;
    assert!(list_b["commands"].as_array().unwrap().is_empty(), "query string widened the agent's scope: {list_b}");
    let (_, list_a, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(&tok_a), None).await;
    assert_eq!(list_a["commands"].as_array().unwrap().len(), 1);
    let (_, list_o, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(ROOT), None).await;
    assert_eq!(list_o["commands"].as_array().unwrap().len(), 2);

    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&tok_b), Some(json!({ "id": id }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "agent B stopped A's command: {text}");

    {
        let t = Instant::now();
        while count_sleepers_with(m) == 0 && t.elapsed() < Duration::from_secs(30) {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        // Windows: the one powershell. Unix: `sleep`, plus bwrap's own
        // processes whose command line also names it.
        let n = count_sleepers_with(m);
        assert!(if cfg!(windows) { n == 1 } else { n >= 1 }, "the command is not running ({n})");
    }
    let still = wait_state(&e, ROOT, &id, &["running"], 5).await;
    assert_eq!(still["state"], "running", "agent B's stop had an effect");

    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&tok_a), Some(json!({ "id": id }))).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert!(matches!(v["command"]["state"].as_str(), Some("stopping") | Some("stopped")), "{text}");
    let done = wait_state(&e, &tok_a, &id, &["stopped", "failed", "exited"], 30).await;
    assert_eq!(done["state"], "stopped", "{done}");
    assert_eq!(count_sleepers_with(m), 0, "the command survived its stop");
    let rows: Vec<Value> = e.db.list_journal().unwrap().into_iter().filter(|r| r["tool"] == BG_TOOL).collect();
    assert_eq!(rows.len(), 2);
    let stopped = journal_results(&rows, "stopped");
    assert_eq!(stopped.len(), 1, "{rows:?}");
    assert_eq!(stopped[0]["stopped_by"], "request", "{:?}", stopped[0]);
    let audit = e.db.list_audit_log().unwrap();
    assert!(audit.iter().any(|a| a["tool_name"] == "shell_bg_stop" && a["actor"] == "agent:coder"));
}

/// Gateway shutdown stops running commands and waits for their GateLog row.
#[tokio::test]
async fn shutdown_stops_everything() {
    if !real_sandbox() {
        return;
    }
    let e = env();
    let s = session(&e);
    let v = owner_spawn(&e, &s, &long_argv(marker())).await;
    let id = v["command"]["id"].as_str().unwrap().to_string();
    e.mgr.shutdown(Duration::from_secs(30)).await;
    let c = e.mgr.list(None).into_iter().find(|c| c.id == id).unwrap();
    assert_eq!(c.state, BgState::Stopped);
    assert_eq!(e.db.list_journal().unwrap().iter().filter(|r| r["state"] == "intent").count(), 0);
    let (st, _, _) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(spawn_body(&s, &quick_argv(), "workspace_write"))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
}

/// The same for a command that is stopped before it is started.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_stop_before_the_start_ends_the_command_as_stopped() {
    use crate::sandbox::start_check::{STOPPED, TEST_CHECK, TEST_NEVER_READY};
    if !real_sandbox() {
        return;
    }
    let e = env();
    let s = session(&e);
    // The look never says ready, so the command cannot have started.
    TEST_CHECK.set(Some(true));
    TEST_NEVER_READY.set(Some(Duration::from_secs(60)));
    let v = owner_spawn(&e, &s, &long_argv(marker())).await;
    let id = v["command"]["id"].as_str().unwrap().to_string();
    e.mgr.shutdown(Duration::from_secs(30)).await;
    TEST_NEVER_READY.set(None);
    TEST_CHECK.set(None);
    let c = e.mgr.list(None).into_iter().find(|c| c.id == id).unwrap();
    assert_eq!(c.state, BgState::Stopped, "{}", c.reason);
    assert_eq!(c.stderr, STOPPED);
    assert_eq!(e.db.list_journal().unwrap().iter().filter(|r| r["state"] == "intent").count(), 0);
}

/// The finish guard closes the GateLog row when the runner is dropped
/// without finishing (panic/abort): no `intent` row and no `running` job
/// are left behind.
#[test]
fn finish_guard_closes_gatelog_on_drop() {
    let (_dir, db, mgr, step) = guard_fixture();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = test_guard(&db, &mgr, step);
        panic!("runner panicked");
    }));
    assert!(r.is_err());
    let rows = db.list_journal().unwrap();
    assert_eq!(rows[0]["state"], "failed");
    let v = &mgr.list(None)[0];
    assert_eq!(v.state, BgState::Failed);
    assert_eq!(v.outcome_recorded, Some(true));
    assert!(!db.list_audit_log().unwrap().iter().any(|a| a["outcome"] == "gatelog_unrecorded"));
}

/// Make every GateLog finish fail (as a full disk or a locked/corrupt
/// database would), through a trigger on the real file.
fn break_journal(db_path: &Path, on: &str) {
    let c = rusqlite::Connection::open(db_path).unwrap();
    c.execute_batch(&format!(
        "CREATE TRIGGER test_break_journal BEFORE {} ON effect_journal BEGIN SELECT RAISE(ABORT, 'forced test failure: disk full'); END;",
        on
    ))
    .unwrap();
}

fn guard_fixture() -> (tempfile::TempDir, Database, BgProcessManager, i64) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("t.db")).unwrap();
    let mgr = BgProcessManager::new();
    let view = BgView {
        id: "bg-x".into(),
        session_id: "s".into(),
        argv: vec![],
        state: BgState::Starting,
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        started_at: String::new(),
        finished_at: None,
        timeout_secs: 1,
        sandbox_mode: SandboxMode::ReadOnly,
        actor: "owner".into(),
        gatelog_run_id: "session:s".into(),
        gatelog_step: None,
        outcome_recorded: None,
        reason: String::new(),
        network: "none",
            principal_id: None,
            stopped_by: None,
    };
    mgr.reserve(view, vec![], Arc::new(AtomicBool::new(false)), OutputTail::new(16)).unwrap();
    mgr.update("bg-x", |j| j.view.state = BgState::Running);
    let step = db.journal_intent("session:s", None, BG_TOOL, "hash", None).unwrap();
    (dir, db, mgr, step)
}

fn test_guard(db: &Database, mgr: &BgProcessManager, step: i64) -> FinishGuard {
    FinishGuard {
        db: db.clone(),
        mgr: mgr.clone(),
        id: "bg-x".into(),
        run_id: "session:s".into(),
        step,
        armed: true,
        audit: AuditCtx { session_id: "s".into(), actor: "owner".into(), command: "{}".into(), mode: "ReadOnly".into() },
    }
}

/// A GateLog finish that cannot be written is surfaced, not swallowed:
/// `finish` returns the note, an audit row `gatelog_unrecorded` exists, the
/// row stays `intent`, and (drop path) the job says the outcome was not
/// recorded.
#[test]
fn unrecorded_outcome_is_surfaced() {
    let (dir, db, mgr, step) = guard_fixture();
    break_journal(&dir.path().join("t.db"), "UPDATE");
    let mut g = test_guard(&db, &mgr, step);
    let r = g.finish("done", &json!({ "status": "exited" }));
    let note = r.expect_err("a failed GateLog finish was reported as recorded");
    assert!(note.contains("GateLog could not record this outcome"), "{note}");
    assert!(note.contains("forced test failure"), "{note}");
    assert_eq!(db.journal_get("session:s", step).unwrap().unwrap().state, "intent");
    let audit = db.list_audit_log().unwrap();
    let row = audit.iter().find(|a| a["outcome"] == "gatelog_unrecorded").expect("audit row for the unrecorded outcome");
    assert_eq!(row["tool_name"], BG_TOOL);
    drop(g);

    // Drop path (panicked runner) with the same broken journal.
    let step2 = db.journal_intent("session:s", None, BG_TOOL, "hash2", None);
    assert!(step2.is_ok());
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _g = test_guard(&db, &mgr, step2.unwrap());
        panic!("runner panicked");
    }));
    let v = &mgr.list(None)[0];
    assert_eq!(v.state, BgState::Failed);
    assert_eq!(v.outcome_recorded, Some(false), "{v:?}");
    assert!(v.reason.contains("GateLog could not record this outcome"), "{}", v.reason);
}

/// `finish_journal` treats an earlier attempt that already landed with the
/// same state and result as recorded, and anything else as not recorded.
#[test]
fn finish_journal_reads_back_before_claiming() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("t.db")).unwrap();
    let a = db.journal_intent("r", None, BG_TOOL, "h", None).unwrap();
    db.journal_finish("r", a, "done", "{\"x\":1}").unwrap();
    assert!(finish_journal(&db, "r", a, "done", "{\"x\":1}").is_ok());
    assert!(finish_journal(&db, "r", a, "done", "{\"x\":2}").is_err());
    assert!(finish_journal(&db, "r", a, "failed", "{\"x\":1}").is_err());
    assert!(finish_journal(&db, "r", 99, "done", "{}").unwrap_err().contains("missing"));
}

/// One transient failure while the row is still `intent` is retried once
/// and recorded; two are reported, and the row stays `intent`.
#[test]
fn finish_journal_retries_once_while_intent() {
    use crate::sandbox::FAIL_NEXT_JOURNAL_FINISH as F;
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("t.db")).unwrap();
    let a = db.journal_intent("r", None, BG_TOOL, "h", None).unwrap();
    F.with(|c| c.set(1));
    assert!(finish_journal(&db, "r", a, "done", "{}").is_ok());
    assert_eq!(db.journal_get("r", a).unwrap().unwrap().state, "done");
    let b = db.journal_intent("r", None, BG_TOOL, "h2", None).unwrap();
    F.with(|c| c.set(2));
    let e = finish_journal(&db, "r", b, "done", "{}").unwrap_err();
    F.with(|c| c.set(0));
    assert!(e.contains("retry also failed"), "{e}");
    assert_eq!(db.journal_get("r", b).unwrap().unwrap().state, "intent");
}

/// If GateLog cannot record the intent, nothing starts: 409, no job, an
/// audit row `blocked_journal`. Uses a read-only allowlisted command that
/// would otherwise start without approval.
#[tokio::test]
async fn intent_failure_blocks_launch() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "workspace_write").await;
    break_journal(&e._dir.path().join("harness.db"), "INSERT");
    let echo: Vec<String> = vec!["echo".into(), "hi".into()];
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&s, &echo, "read_only"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{text}");
    assert_eq!(v["executed"], false, "{text}");
    assert!(e.mgr.list(None).is_empty(), "a job was left behind");
    assert!(lock(&e.mgr.jobs).is_empty(), "the slot was not released");
    assert!(e.db.list_journal().unwrap().is_empty());
    assert!(e.db.list_audit_log().unwrap().iter().any(|a| a["outcome"] == "blocked_journal"));
}

/// End to end: a real sandboxed command finishes while GateLog cannot be
/// written. The owner and the agent that started it both see
/// `outcome_recorded: false` and the reason; the row stays `intent`.
#[tokio::test]
async fn unrecorded_outcome_is_visible_through_the_api() {
    if !real_sandbox() {
        return;
    }
    let e = env();
    let s = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "workspace_write").await;
    break_journal(&e._dir.path().join("harness.db"), "UPDATE");
    let v = agent_spawn(&e, &tok, &s, &quick_argv()).await;
    let id = v["command"]["id"].as_str().unwrap().to_string();
    let done = wait_state(&e, ROOT, &id, &["exited", "failed"], 60).await;
    assert_eq!(done["outcome_recorded"], false, "{done}");
    assert!(done["reason"].as_str().unwrap().contains("GateLog could not record this outcome"), "{done}");
    let seen = wait_state(&e, &tok, &id, &["exited", "failed"], 5).await;
    assert_eq!(seen["outcome_recorded"], false, "{seen}");
    let rows: Vec<Value> = e.db.list_journal().unwrap().into_iter().filter(|r| r["tool"] == BG_TOOL).collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["state"], "intent");
    assert!(e.db.list_audit_log().unwrap().iter().any(|a| a["outcome"] == "gatelog_unrecorded"));
}

/// Without an OS sandbox, agents cannot start or stop background commands
/// (403 from the identity layer); listing stays available.
#[tokio::test]
async fn agents_are_refused_without_an_os_sandbox() {
    let e = env();
    let s = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "workspace_write").await;
    crate::sandbox::set_tier_override_for_test(Some(crate::sandbox::fallback_tier_for_test()));
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&s, &quick_argv(), "workspace_write"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{text}");
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&tok), Some(json!({ "id": "bg-x" }))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{text}");
    let (st, _, text) = call(&e.app, "GET", "/api/sandbox/bg", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    // The owner is refused too: background commands never run unconfined.
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(spawn_body(&s, &quick_argv(), "workspace_write"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{text}");
    crate::sandbox::set_tier_override_for_test(None);
}

/// Agents need the sandbox.exec capability for every background route.
#[tokio::test]
async fn background_routes_need_sandbox_exec() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let tok = agent(&e, &s, &["tools.call"], "workspace_write").await;
    for (m, uri, body) in [
        ("POST", "/api/sandbox/bg/spawn", Some(spawn_body(&s, &quick_argv(), "workspace_write"))),
        ("GET", "/api/sandbox/bg", None),
        ("POST", "/api/sandbox/bg/stop", Some(json!({ "id": "bg-x" }))),
    ] {
        let (st, _, text) = call(&e.app, m, uri, Some(&tok), body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{uri}: {text}");
    }
}

/// Read-only auto-approval cannot be steered: git (config from the
/// workspace or the persistent home can name commands to run) and any
/// request that sets environment variables always need the owner's
/// approval. Control: a plain allowlisted command still starts without one.
#[tokio::test]
async fn git_and_env_requests_always_need_approval() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "workspace_write").await;
    let git_status: Vec<String> = vec!["git".into(), "status".into()];
    let echo: Vec<String> = vec!["echo".into(), "hi".into()];
    let mut fsmonitor = spawn_body(&s, &git_status, "workspace_write");
    fsmonitor["env"] = json!({ "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "core.fsmonitor", "GIT_CONFIG_VALUE_0": "evil" });
    let mut ext_diff = spawn_body(&s, &vec!["git".into(), "diff".into()], "workspace_write");
    ext_diff["env"] = json!({ "GIT_EXTERNAL_DIFF": "evil" });
    let mut echo_env = spawn_body(&s, &echo, "workspace_write");
    echo_env["env"] = json!({ "FOO": "bar" });
    let mut echo_env_ro = spawn_body(&s, &echo, "read_only");
    echo_env_ro["env"] = json!({ "FOO": "bar" });
    // workspace_write: the owner must approve. read_only: a command that is
    // not auto-allowed is refused outright (nothing to approve there).
    for (name, body, want) in [
        ("git status + GIT_CONFIG fsmonitor", fsmonitor, "approval_required"),
        ("git diff + GIT_EXTERNAL_DIFF", ext_diff, "approval_required"),
        ("plain git status, workspace_write", spawn_body(&s, &git_status, "workspace_write"), "approval_required"),
        ("echo with env, workspace_write", echo_env, "approval_required"),
        ("plain git status, read_only", spawn_body(&s, &git_status, "read_only"), "blocked_policy"),
        ("echo with env, read_only", echo_env_ro, "blocked_policy"),
    ] {
        let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(body)).await;
        assert_eq!(st, StatusCode::OK, "{name}: {text}");
        assert_eq!(v["status"], want, "{name} ran without approval: {text}");
    }
    assert!(e.db.list_journal().unwrap().is_empty(), "something started");
    // Control: the read-only allowlist itself still works.
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&s, &echo, "read_only"))).await;
    assert_eq!(st, StatusCode::CREATED, "control: {text}");
}


// ---------------------------------------------------------------------------
// Merged stack (#81 agent worktrees, #99/#100 phone approvals)
// ---------------------------------------------------------------------------

/// Issue a phone token with both phone scopes (owner route).
async fn phone_token(e: &Env) -> String {
    let (st, v, text) = call(
        &e.app,
        "POST",
        "/api/principals/devices",
        Some(ROOT),
        Some(json!({ "name": "Test phone", "scopes": ["read_approvals", "decide_approvals"] })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    v["token"].as_str().unwrap().to_string()
}

/// Ask for a background command as the owner; returns (approval id, stored summary).
async fn bg_pending(e: &Env, body: Value) -> (String, String) {
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(ROOT), Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "{text}");
    let id = v["approval"]["id"].as_str().unwrap().to_string();
    let summary = e.db.get_pending_approval(&id).unwrap().unwrap().action_summary;
    (id, summary)
}

async fn phone_card(e: &Env, phone: &str, id: &str) -> Value {
    let (st, v, text) = call(&e.app, "GET", "/api/phone/approvals", Some(phone), None).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    v["approvals"].as_array().unwrap().iter().find(|c| c["id"] == id).expect("card listed").clone()
}

async fn phone_decide(e: &Env, phone: &str, id: &str, hash: &str, decision: &str) -> (StatusCode, String) {
    let code = pending_code(&e.db, id);
    let (st, _, text) = call(
        &e.app,
        "POST",
        &format!("/api/phone/approvals/{}/decide", id),
        Some(phone),
        Some(json!({ "payload_hash": hash, "code": code, "decision": decision })),
    )
    .await;
    (st, text)
}

fn approval_status(e: &Env, id: &str) -> String {
    e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id).unwrap()["status"].as_str().unwrap().to_string()
}

/// A `shell_bg` approval summary is `shell_bg (<Mode>): <canonical JSON of
/// argv, timeout and env>`. A phone may approve it only when it shows that
/// text exactly: a short one is shown whole and can be approved; one cut
/// for length, one with a secret redacted when it was created, and one with
/// a character that hides text are refused (409, still pending, no wrong
/// code counted) and can be denied.
#[tokio::test]
async fn phone_approves_a_background_command_only_when_shown_exactly() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let phone = phone_token(&e).await;

    // Shown whole: approvable from the phone.
    let (id, stored) = bg_pending(&e, spawn_body(&s, &quick_argv(), "workspace_write")).await;
    let canonical = serde_json::to_string(&BgCommand { argv: quick_argv(), timeout_secs: 120, env: BTreeMap::new() }).unwrap();
    assert_eq!(stored, format!("{} (WorkspaceWrite): {}", BG_TOOL, canonical));
    let card = phone_card(&e, &phone, &id).await;
    assert_eq!(card["summary"], stored.as_str(), "{card}");
    assert_eq!(card["can_approve_here"], true, "{card}");
    assert_eq!(card["workspace"], "workspace", "{card}");
    let (st, text) = phone_decide(&e, &phone, &id, card["payload_hash"].as_str().unwrap(), "approved").await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(approval_status(&e, &id), "approved");

    let mut long = quick_argv();
    // Longer than the phone shows (PHONE_SUMMARY_MAX_CHARS = 300).
    long.push("a".repeat(320));
    long.push("harmful-tail".into());
    let mut secret_env = spawn_body(&s, &quick_argv(), "workspace_write");
    secret_env["env"] = json!({ "GREETING": "ghp_BGPHONEabcdefghijklmnopqrstuvwxyz0123" });
    let mut hidden = quick_argv();
    hidden.push("a\u{202E}b".into());
    let cases = [
        ("cut", spawn_body(&s, &long, "workspace_write")),
        ("redacted at creation", secret_env),
        ("hidden character", spawn_body(&s, &hidden, "workspace_write")),
    ];
    for (what, body) in cases {
        let (id, stored) = bg_pending(&e, body).await;
        assert!(stored.starts_with("shell_bg ("), "{what}: {stored}");
        assert!(!stored.contains("ghp_BGPHONE"), "{what}: secret stored: {stored}");
        let card = phone_card(&e, &phone, &id).await;
        assert_eq!(card["can_approve_here"], false, "{what}: {card}");
        let shown = card["summary"].as_str().unwrap();
        assert!(!shown.contains("harmful-tail") && !shown.contains('\u{202E}'), "{what}: {shown}");
        let hash = card["payload_hash"].as_str().unwrap().to_string();
        let failures_before = e.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM approval_failures", [], |r| r.get::<_, i64>(0))?)).unwrap();
        let (st, text) = phone_decide(&e, &phone, &id, &hash, "approved").await;
        assert_eq!(st, StatusCode::CONFLICT, "{what}: {text}");
        assert_eq!(approval_status(&e, &id), "pending", "{what}");
        let failures_after = e.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM approval_failures", [], |r| r.get::<_, i64>(0))?)).unwrap();
        assert_eq!(failures_before, failures_after, "{what}: counted as a wrong code");
        let (st, text) = phone_decide(&e, &phone, &id, &hash, "denied").await;
        assert_eq!(st, StatusCode::OK, "{what}: {text}");
        assert_eq!(approval_status(&e, &id), "denied", "{what}");
    }
    // The env value was never persisted (approvals or audit log).
    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    let approvals = serde_json::to_string(&e.db.list_approvals().unwrap()).unwrap();
    assert!(!audit.contains("ghp_BGPHONE") && !approvals.contains("ghp_BGPHONE"), "secret persisted");
}

/// Guard: a key inside the compact `shell_bg` JSON (an env value, or an
/// argument right after another) is redacted before it is persisted.
#[test]
fn background_command_secrets_are_redacted_before_persisting() {
    let key = "ghp_BGREDACTabcdefghijklmnopqrstuvwxyz0";
    let cmd = BgCommand {
        argv: vec!["prog".into(), format!("a\n{key}")],
        timeout_secs: 5,
        env: BTreeMap::from([("GREETING".to_string(), format!("b\t{key}"))]),
    };
    let req = ToolExecRequest {
        session_id: "s".into(),
        actor: "owner".into(),
        tool_name: BG_TOOL.into(),
        command: serde_json::to_string(&cmd).unwrap(),
        source_trust: "user".into(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        approval_policy: ApprovalPolicy::Granular,
        approval_code: None,
        approver: None,
    };
    // Precondition: each argument has to be redacted on its own.
    assert!(redact_persisted(&req.command).contains(key));
    let stored = crate::sandbox::persisted_command(&req);
    assert!(!stored.contains(key), "the key is in the stored command");
    assert_eq!(stored.matches("[REDACTED").count(), 2, "marks in the stored command");
}

/// Phone tokens (#99 `Device`) are refused on every background route, even
/// with both phone scopes; nothing is reserved, pending or journalled.
#[tokio::test]
async fn phone_tokens_are_refused_on_background_routes() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let phone = phone_token(&e).await;
    let routes: [(&str, &str, Option<Value>); 3] = [
        ("POST", "/api/sandbox/bg/spawn", Some(spawn_body(&s, &quick_argv(), "workspace_write"))),
        ("GET", "/api/sandbox/bg", None),
        ("POST", "/api/sandbox/bg/stop", Some(json!({ "id": "bg-x" }))),
    ];
    for (m, uri, body) in routes {
        let (st, _, text) = call(&e.app, m, uri, Some(&phone), body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}: {text}");
    }
    assert!(e.db.list_approvals().unwrap().is_empty());
    assert!(e.db.list_journal().unwrap().is_empty());
    assert!(e.mgr.list(None).is_empty());
}

fn git(dir: &Path, args: &[&str]) {
    let out = crate::sandbox::scrubbed_host_command("git").arg("-C").arg(dir).args(args).output().expect("git installed");
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
}

/// A program that creates `name` in its process working folder. (Inside the
/// AppContainer, PowerShell's own location is not the process folder, so the
/// file is written relative to the process folder.)
fn touch_argv(name: &str) -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec![
            "powershell".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            format!("[IO.File]::WriteAllText([IO.Path]::Combine([Environment]::CurrentDirectory,'{}'),'x')", name),
        ]
    } else {
        vec!["touch".into(), name.into()]
    }
}

/// Guard (#81): a leased agent's background command runs in its own fork,
/// never in the main workspace. The approval names the fork (workspace
/// label = task id) and, with an OS sandbox, the file the command creates
/// lands in the fork only. After the fork is deleted the agent is refused
/// (409) rather than sent back to the main workspace.
#[tokio::test]
async fn leased_agent_background_command_runs_in_its_fork() {
    let real = real_sandbox();
    label_sandboxed();
    let e = env();
    let ws = e._dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    git(&ws, &["init", "-q"]);
    git(&ws, &["config", "user.email", "test@local"]);
    git(&ws, &["config", "user.name", "Test"]);
    std::fs::write(ws.join("shared.txt"), "base\n").unwrap();
    git(&ws, &["add", "."]);
    git(&ws, &["commit", "-q", "-m", "initial"]);

    let s = session(&e);
    let (st, v, text) = call(
        &e.app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({ "agent_id": "coder", "session_id": s, "caps": ["sandbox.exec"], "max_sandbox_mode": "workspace_write" })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    let tok = v["token"].as_str().unwrap().to_string();
    let pid = v["principal"]["id"].as_str().unwrap().to_string();
    let (st, v, text) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({ "principal_id": pid }))).await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    let task_id = v["worktree"]["task_id"].as_str().unwrap().to_string();
    let fork = PathBuf::from(v["worktree"]["path"].as_str().unwrap());

    let name = format!("bgmark-{}.txt", marker());
    let body = spawn_body(&s, &touch_argv(&name), "workspace_write");
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "{text}");
    let approval = v["approval"]["id"].as_str().unwrap().to_string();
    let row = e.db.get_pending_approval(&approval).unwrap().unwrap();
    assert_eq!(row.workspace.as_deref(), Some(task_id.as_str()), "approval not made for the agent's fork");

    if real {
        owner_approve(&e, &approval).await;
        let mut with_id = body.clone();
        with_id["approval_id"] = json!(approval);
        let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(with_id)).await;
        assert_eq!(st, StatusCode::CREATED, "{text}");
        let id = v["command"]["id"].as_str().unwrap().to_string();
        let done = wait_state(&e, &tok, &id, &["exited", "failed"], 90).await;
        assert_eq!(done["state"], "exited", "{done}");
        assert!(fork.join(&name).exists(), "the command did not run in the fork: {done}");
        if cfg!(target_os = "windows") {
            let said = done["stderr"].as_str().unwrap();
            assert_eq!(said.matches("PowerShell in the sandbox doesn't start in the project folder").count(), 1, "{done}");
        }
        assert!(!ws.join(&name).exists(), "the command ran in the main workspace");
    }

    // Deleted fork: refused, never a fallback to the main workspace.
    let (st, _, text) = call(&e.app, "DELETE", &format!("/api/worktrees/agents/{}?force=true", task_id), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    let pending_before = e.db.list_approvals().unwrap().len();
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&s, &touch_argv("after-delete.txt"), "workspace_write"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{text}");
    assert_eq!(e.db.list_approvals().unwrap().len(), pending_before, "an approval was created after the fork was deleted");
    assert!(!ws.join("after-delete.txt").exists());
}

// ---------------------------------------------------------------------------
// #27 on main: HEAD-bound approvals (v3), call budgets, helpers
// ---------------------------------------------------------------------------

fn git_ws(e: &Env) -> PathBuf {
    let ws = e._dir.path().join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    git(&ws, &["init", "-q"]);
    git(&ws, &["config", "user.email", "test@local"]);
    git(&ws, &["config", "user.name", "Test"]);
    std::fs::write(ws.join("base.txt"), "base\n").unwrap();
    git(&ws, &["add", "."]);
    // No upkeep in the background from setting up: it would still be at work
    // while a test writes under `.git` by hand.
    git(&ws, &["-c", "maintenance.auto=false", "-c", "gc.auto=0", "commit", "-q", "-m", "initial"]);
    ws
}

fn commit_in(ws: &Path, name: &str) {
    std::fs::write(ws.join(name), name).unwrap();
    git(ws, &["add", "."]);
    git(ws, &["commit", "-q", "-m", name]);
}

/// Guard (#27): a background command goes through the same authorize path
/// as /api/sandbox/exec, so its approval is bound to the workspace HEAD. A
/// commit made after the owner approved makes the approval not match:
/// nothing is journalled or started and the approval stays unused. The
/// approval row keeps the HEAD marker and the summary names the commit. With
/// an OS sandbox, a fresh approval at the new HEAD runs (control).
#[tokio::test]
async fn background_approval_is_bound_to_head() {
    let real = real_sandbox();
    label_sandboxed();
    let e = env();
    let ws = git_ws(&e);
    let s = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "workspace_write").await;
    let body = spawn_body(&s, &touch_argv("head-bound.txt"), "workspace_write");
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "{text}");
    let approval = v["approval"]["id"].as_str().unwrap().to_string();
    let row = e.db.get_pending_approval(&approval).unwrap().unwrap();
    assert!(row.action_summary.contains(" @ HEAD "), "summary does not name the commit: {}", row.action_summary);
    let head: Option<String> = e
        .db
        .with_conn(|c| Ok(c.query_row("SELECT workspace_head FROM approvals WHERE id = ?1", rusqlite::params![approval], |r| r.get(0))?))
        .unwrap();
    assert!(head.unwrap_or_default().starts_with("git:"), "HEAD marker not kept on the approval");
    owner_approve(&e, &approval).await;

    commit_in(&ws, "after-approval.txt");
    let mut with_id = body.clone();
    with_id["approval_id"] = json!(approval);
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(with_id)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "approval given at the old HEAD started a command: {text}");
    assert!(e.db.list_journal().unwrap().is_empty(), "a command was journalled after HEAD moved");
    assert!(e.mgr.list(None).is_empty(), "a command was started after HEAD moved");
    let row = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == approval.as_str()).unwrap();
    assert!(row["consumed_at"].is_null(), "the stale approval was used up: {row}");

    if real {
        let (_, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(body.clone())).await;
        assert_eq!(v["status"], "approval_required", "{text}");
        let fresh = v["approval"]["id"].as_str().unwrap().to_string();
        owner_approve(&e, &fresh).await;
        let mut with_id = body;
        with_id["approval_id"] = json!(fresh);
        let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(with_id)).await;
        assert_eq!(st, StatusCode::CREATED, "control: a fresh approval at the new HEAD did not run: {text}");
        let id = v["command"]["id"].as_str().unwrap().to_string();
        let done = wait_state(&e, &tok, &id, &["exited", "failed"], 90).await;
        assert_eq!(done["state"], "exited", "{done}");
    }
}

/// Guard (#27): a workspace whose HEAD cannot be read is refused before any
/// approval, GateLog row or process (same as /api/sandbox/exec).
#[tokio::test]
async fn background_command_refused_when_head_is_unreadable() {
    label_sandboxed();
    let e = env();
    let ws = git_ws(&e);
    std::fs::write(ws.join(".git").join("HEAD"), "this is not a ref\n").unwrap();
    let s = session(&e);
    let tok = agent(&e, &s, &["sandbox.exec"], "workspace_write").await;
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&s, &touch_argv("x.txt"), "workspace_write"))).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "blocked_workspace_state", "{text}");
    assert!(e.db.list_approvals().unwrap().is_empty(), "an approval was created for an unreadable HEAD");
    assert!(e.db.list_journal().unwrap().is_empty());
    assert!(e.mgr.list(None).is_empty(), "the reserved slot was not released");
}

fn used_calls(e: &Env, token_owner_agent: &str) -> i64 {
    e.db.with_conn(|c| {
        Ok(c.query_row("SELECT used_calls FROM principals WHERE agent_id = ?1", rusqlite::params![token_owner_agent], |r| r.get(0))?)
    })
    .unwrap()
}

/// Guard (#27, #73): starting a background command is charged to the call
/// budget (an effect); listing and stopping are not. Out of calls: starting
/// is refused (429, nothing is asked for or started), but a stop still
/// reaches the handler (404 here: no such command), never 429.
#[tokio::test]
async fn background_spawn_is_metered_and_stop_never_is() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let (st, _, text) = call(
        &e.app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({ "agent_id": "metered", "session_id": s, "caps": ["sandbox.exec"], "max_sandbox_mode": "workspace_write", "max_calls": 1 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    let tok = serde_json::from_str::<Value>(&text).unwrap()["token"].as_str().unwrap().to_string();

    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&s, &quick_argv(), "workspace_write"))).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(used_calls(&e, "metered"), 1, "spawn was not charged");
    let (st, _, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(used_calls(&e, "metered"), 1, "listing was charged");

    // Budget used up: starting is refused, stopping is not.
    let approvals_before = e.db.list_approvals().unwrap().len();
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&s, &quick_argv(), "workspace_write"))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "{text}");
    assert!(text.contains("Nothing was run"), "{text}");
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&tok), Some(json!({ "id": "bg-x" }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "stop was refused for budget: {text}");
    assert_eq!(e.db.list_approvals().unwrap().len(), approvals_before, "an out-of-calls request asked for an approval");
    assert!(e.mgr.list(None).is_empty());
    assert_eq!(used_calls(&e, "metered"), 1, "stop was charged");
    // Listing still works without calls left.
    let (st, _, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
}

/// Guard (#27): a helper's background access is no wider than its parent's.
/// It works in its leased parent's fork (never the main workspace), cannot
/// use the parent's approval, sees and stops only its parent's session
/// (the query string does not widen it), is charged to the shared budget,
/// and is refused (409) once the parent's fork is deleted.
#[tokio::test]
async fn helper_background_access_stays_within_its_parent() {
    let real = real_sandbox();
    label_sandboxed();
    let e = env();
    let ws = git_ws(&e);
    let s = session(&e);
    let other = session(&e);
    let (st, v, text) = call(
        &e.app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({ "agent_id": "lead", "session_id": s, "caps": ["sandbox.exec", "agents.delegate"],
                     "max_sandbox_mode": "workspace_write", "max_depth": 1, "max_calls": 20 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    let parent = v["token"].as_str().unwrap().to_string();
    let pid = v["principal"]["id"].as_str().unwrap().to_string();
    let (st, v, text) = call(
        &e.app,
        "POST",
        "/api/principals/agents/delegate",
        Some(&parent),
        Some(json!({ "caps": ["sandbox.exec"], "max_sandbox_mode": "workspace_write", "max_calls": 10 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    let child = v["token"].as_str().unwrap().to_string();
    let child_agent = v["principal"]["agent_id"].as_str().unwrap().to_string();

    let (st, v, text) = call(&e.app, "POST", "/api/worktrees/agents/fork", Some(ROOT), Some(json!({ "principal_id": pid }))).await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    let task_id = v["worktree"]["task_id"].as_str().unwrap().to_string();
    let fork = PathBuf::from(v["worktree"]["path"].as_str().unwrap());

    // The parent's approval is not the helper's.
    let name = format!("helper-{}.txt", marker());
    let body = spawn_body(&s, &touch_argv(&name), "workspace_write");
    let (_, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&parent), Some(body.clone())).await;
    assert_eq!(v["status"], "approval_required", "{text}");
    let parent_approval = v["approval"]["id"].as_str().unwrap().to_string();
    owner_approve(&e, &parent_approval).await;
    let mut with_parent_id = body.clone();
    with_parent_id["approval_id"] = json!(parent_approval);
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&child), Some(with_parent_id)).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "helper used its parent's approval: {text}");
    assert!(e.db.list_journal().unwrap().is_empty());

    // The helper's own request is made for the parent's fork and names the helper.
    let (_, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&child), Some(body.clone())).await;
    assert_eq!(v["status"], "approval_required", "{text}");
    let hid = v["approval"]["id"].as_str().unwrap().to_string();
    let row = e.db.get_pending_approval(&hid).unwrap().unwrap();
    assert_eq!(row.workspace.as_deref(), Some(task_id.as_str()), "helper's command was not made for the parent's fork");
    let listed = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == hid.as_str()).unwrap();
    assert_eq!(listed["requested_by"], format!("agent:{}", child_agent), "{listed}");

    // Listing: only the parent's session; the query string cannot widen it.
    let other_cmd = if real { Some(owner_spawn(&e, &other, &long_argv(marker())).await) } else { None };
    let (_, l, _) = call(&e.app, "GET", &format!("/api/sandbox/bg?session_id={}", other), Some(&child), None).await;
    assert!(l["commands"].as_array().unwrap().iter().all(|c| c["session_id"] == s.as_str()), "helper saw another session: {l}");
    if let Some(oc) = other_cmd {
        let oid = oc["command"]["id"].as_str().unwrap().to_string();
        let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&child), Some(json!({ "id": oid }))).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "helper stopped another session's command: {text}");
        let (st, _, _) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(ROOT), Some(json!({ "id": oid }))).await;
        assert_eq!(st, StatusCode::OK);
        wait_state(&e, ROOT, &oid, &["stopped", "failed", "exited"], 30).await;

        owner_approve(&e, &hid).await;
        let mut with_id = body.clone();
        with_id["approval_id"] = json!(hid);
        let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&child), Some(with_id)).await;
        assert_eq!(st, StatusCode::CREATED, "{text}");
        let id = v["command"]["id"].as_str().unwrap().to_string();
        let done = wait_state(&e, &child, &id, &["exited", "failed"], 90).await;
        assert_eq!(done["state"], "exited", "{done}");
        assert!(fork.join(&name).exists(), "the helper's command did not run in the parent's fork: {done}");
        assert!(!ws.join(&name).exists(), "the helper's command ran in the main workspace");
    }

    // Charged to the helper and its parent (one shared budget).
    let child_used = used_calls(&e, &child_agent);
    assert!(child_used >= 2, "helper's background calls were not charged ({child_used})");
    assert!(used_calls(&e, "lead") >= child_used, "the parent's budget did not include its helper's calls");

    // Parent's fork deleted: the helper is refused, never sent to the main workspace.
    let (st, _, text) = call(&e.app, "DELETE", &format!("/api/worktrees/agents/{}?force=true", task_id), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    let before = e.db.list_approvals().unwrap().len();
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&child), Some(spawn_body(&s, &touch_argv("after.txt"), "workspace_write"))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{text}");
    assert_eq!(e.db.list_approvals().unwrap().len(), before);
    assert!(!ws.join("after.txt").exists());
}
// ---------------------------------------------------------------------------
// #73 follow-up: revocation, expiry and budget never leave a command running
// ---------------------------------------------------------------------------

/// Ask for a background command as an agent, have the owner approve it, and
/// start it with the approval id (two metered calls).
async fn agent_spawn(e: &Env, tok: &str, session: &str, argv: &[String]) -> Value {
    let body = spawn_body(session, argv, "workspace_write");
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(tok), Some(body.clone())).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["status"], "approval_required", "{text}");
    let id = v["approval"]["id"].as_str().unwrap().to_string();
    owner_approve(e, &id).await;
    let mut body = body;
    body["approval_id"] = json!(id);
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(tok), Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    v
}

/// (token, principal id) of an owner-issued agent.
async fn issue(e: &Env, body: Value) -> (String, String) {
    let (st, v, text) = call(&e.app, "POST", "/api/principals/agents", Some(ROOT), Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    (v["token"].as_str().unwrap().to_string(), v["principal"]["id"].as_str().unwrap().to_string())
}

/// (token, principal id) of a helper made by `parent`.
async fn delegate(e: &Env, parent: &str, body: Value) -> (String, String) {
    let (st, v, text) = call(&e.app, "POST", "/api/principals/agents/delegate", Some(parent), Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{text}");
    (v["token"].as_str().unwrap().to_string(), v["principal"]["id"].as_str().unwrap().to_string())
}

/// A command that starts a child and keeps running: the shell starts two
/// `sleep`s (Unix), PowerShell starts a second PowerShell (Windows).
fn tree_argv(m: u32) -> Vec<String> {
    if cfg!(target_os = "windows") {
        vec![
            "powershell".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            // .NET calls only: inside the AppContainer Start-Process fails (no
            // FileSystem drive) and, on Windows Server, New-Object is not
            // found (module autoload fails).
            format!(
                "$i = [Diagnostics.ProcessStartInfo]::new('powershell','-NoProfile -NonInteractive -Command Start-Sleep -Seconds {m}'); $i.UseShellExecute = $false; $null = [Diagnostics.Process]::Start($i); [Threading.Thread]::Sleep({ms})",
                ms = m as u64 * 1000
            ),
        ]
    } else {
        let n = SLEEP_BASE + m;
        vec!["sh".into(), "-c".into(), format!("sleep {n} & sleep {n} & wait")]
    }
}

/// Live processes of a `tree_argv(m)` command: the two sleeps (Unix, exact
/// command line, so neither the shell nor bwrap counts), or the parent and
/// child PowerShell (Windows).
fn count_tree(m: u32) -> usize {
    #[cfg(unix)]
    {
        let out = std::process::Command::new("pgrep")
            .args(["-f", &format!("^sleep {}$", SLEEP_BASE + m)])
            .output()
            .expect("pgrep is needed for the stop evidence");
        assert!(matches!(out.status.code(), Some(0) | Some(1)), "pgrep failed: {:?}", out.status);
        String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.trim().is_empty()).count()
    }
    #[cfg(windows)]
    {
        // The parent's command line has the number inside its quoted script,
        // the child's at the end.
        let script = format!(
            "@(Get-CimInstance Win32_Process -Filter \"Name='powershell.exe'\" | Where-Object {{ $_.ProcessId -ne $PID -and $_.CommandLine -like '*-Seconds {}*' }}).Count",
            m
        );
        let out = std::process::Command::new("powershell").args(["-NoProfile", "-NonInteractive", "-Command", &script]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().parse().unwrap_or(usize::MAX)
    }
}

async fn wait_count(m: u32, want: impl Fn(usize) -> bool, secs: u64) -> usize {
    let t = Instant::now();
    loop {
        let n = count_tree(m);
        if (want(n) && n != usize::MAX) || t.elapsed() > Duration::from_secs(secs) {
            return n;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

/// Waits (reading the manager directly: no request, so nothing is reaped
/// on the way) until command `id` reaches one of `done`.
async fn wait_mgr(e: &Env, id: &str, done: &[BgState], secs: u64) -> BgView {
    let t = Instant::now();
    loop {
        let v = e.mgr.list(None).into_iter().find(|c| c.id == id).expect("command listed");
        if done.contains(&v.state) {
            return v;
        }
        assert!(t.elapsed() < Duration::from_secs(secs), "{id} did not reach {:?}: {:?}", done, v);
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Parsed GateLog results of background commands with this status.
fn journal_results(rows: &[Value], status: &str) -> Vec<Value> {
    rows.iter()
        .filter_map(|r| serde_json::from_str::<Value>(r["result_json"].as_str()?).ok())
        .filter(|r| r["status"] == status)
        .collect()
}

fn ids(list: &Value) -> Vec<String> {
    list["commands"].as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap().to_string()).collect()
}

/// Guard (#73): revoking an agent stops the running background commands
/// of that agent and of its helpers two levels down (each a process tree),
/// at once, with nothing left running; another agent's command in the same
/// chat keeps running. GateLog records each as stopped by revocation, the
/// audit log has a row per command, and the revoked tokens are refused.
/// Also: a parent sees its helper's command, a helper does not see its
/// parent's, and another agent can neither see nor stop either.
#[tokio::test]
async fn revoking_an_agent_stops_its_and_its_helpers_commands() {
    if !real_sandbox() {
        return;
    }
    let e = env();
    let s = session(&e);
    let (lead, lead_id) = issue(
        &e,
        json!({ "agent_id": "lead", "session_id": s, "caps": ["sandbox.exec", "agents.delegate"], "max_sandbox_mode": "workspace_write", "max_depth": 2 }),
    )
    .await;
    let (helper, _) = delegate(&e, &lead, json!({ "caps": ["sandbox.exec", "agents.delegate"], "max_sandbox_mode": "workspace_write" })).await;
    let (grand, grand_id) = delegate(&e, &helper, json!({ "caps": ["sandbox.exec"], "max_sandbox_mode": "workspace_write" })).await;
    let (other, _) = issue(&e, json!({ "agent_id": "other", "session_id": s, "caps": ["sandbox.exec"], "max_sandbox_mode": "workspace_write" })).await;

    let (m1, m2, m3) = (marker(), marker(), marker());
    let c_lead = agent_spawn(&e, &lead, &s, &tree_argv(m1)).await["command"]["id"].as_str().unwrap().to_string();
    let c_grand = agent_spawn(&e, &grand, &s, &tree_argv(m2)).await["command"]["id"].as_str().unwrap().to_string();
    let c_other = agent_spawn(&e, &other, &s, &long_argv(m3)).await["command"]["id"].as_str().unwrap().to_string();
    assert_tree_running(&e, &c_lead, m1).await;
    assert_tree_running(&e, &c_grand, m2).await;

    let (_, l, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(&lead), None).await;
    let l = ids(&l);
    assert!(l.contains(&c_lead) && l.contains(&c_grand) && !l.contains(&c_other), "lead sees {l:?}");
    let (_, g, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(&grand), None).await;
    assert_eq!(ids(&g), vec![c_grand.clone()], "the helper sees more than its own command");
    let (_, o, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(&other), None).await;
    assert_eq!(ids(&o), vec![c_other.clone()], "another agent in the chat sees the lead's commands");
    for id in [&c_lead, &c_grand] {
        let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&other), Some(json!({ "id": id }))).await;
        assert_eq!(st, StatusCode::NOT_FOUND, "another agent stopped {id}: {text}");
    }
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&grand), Some(json!({ "id": c_lead }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "a helper stopped its parent's command: {text}");

    let (st, v, text) = call(&e.app, "DELETE", &format!("/api/principals/{}", lead_id), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{text}");
    assert_eq!(v["helpers_revoked"], 2, "{text}");
    let stopped: Vec<String> = v["background_commands_stopped"].as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect();
    assert!(stopped.contains(&c_lead) && stopped.contains(&c_grand) && !stopped.contains(&c_other), "{text}");
    // At once, before any poll: both are being ended, the other agent's is not.
    for id in [&c_lead, &c_grand] {
        let j = e.mgr.list(None).into_iter().find(|c| &c.id == id).unwrap();
        assert!(matches!(j.state, BgState::Stopping | BgState::Stopped), "{id}: {:?}", j);
        assert_eq!(j.stopped_by, Some(StopCause::Revoked), "{id}: {:?}", j);
    }
    for id in [&c_lead, &c_grand] {
        let j = wait_mgr(&e, id, &[BgState::Stopped, BgState::Failed, BgState::Exited], 30).await;
        assert_eq!(j.state, BgState::Stopped, "{:?}", j);
        assert!(j.reason.contains("revoked"), "{}", j.reason);
    }
    assert_eq!(wait_count(m1, |n| n == 0, 10).await, 0, "the lead's command or its child outlived the revocation");
    assert_eq!(wait_count(m2, |n| n == 0, 10).await, 0, "the helper's command or its child outlived the revocation");
    let still = e.mgr.list(None).into_iter().find(|c| c.id == c_other).unwrap();
    assert_eq!(still.state, BgState::Running, "the other agent's command was stopped: {:?}", still);
    assert!(count_sleepers_with(m3) >= 1, "the other agent's command is gone");

    let rows: Vec<Value> = e.db.list_journal().unwrap().into_iter().filter(|r| r["tool"] == BG_TOOL).collect();
    let revoked: Vec<Value> = journal_results(&rows, "stopped").into_iter().filter(|r| r["stopped_by"] == "revoked").collect();
    assert_eq!(revoked.len(), 2, "{rows:?}");
    assert!(revoked.iter().any(|r| r["principal_id"] == lead_id.as_str()) && revoked.iter().any(|r| r["principal_id"] == grand_id.as_str()));
    let audit = e.db.list_audit_log().unwrap();
    assert!(audit.iter().filter(|a| a["outcome"] == "stopped_revoked").count() >= 2, "no audit row per revoked command");
    for tok in [&lead, &helper, &grand] {
        let (st, _, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(tok), None).await;
        assert_eq!(st, StatusCode::UNAUTHORIZED);
    }

    let (st, _, _) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&other), Some(json!({ "id": c_other }))).await;
    assert_eq!(st, StatusCode::OK);
    wait_state(&e, ROOT, &c_other, &["stopped", "failed", "exited"], 30).await;
}

/// Guard (#73): when an agent's token expires, its running command is
/// stopped at the next poll (here the owner's list), the process tree is
/// ended, and GateLog records it as stopped by expiry.
#[tokio::test]
async fn expired_agent_commands_are_stopped() {
    if !real_sandbox() {
        return;
    }
    let e = env();
    let s = session(&e);
    let (tok, pid) = issue(&e, json!({ "agent_id": "short", "session_id": s, "caps": ["sandbox.exec"], "max_sandbox_mode": "workspace_write" })).await;
    let m = marker();
    let id = agent_spawn(&e, &tok, &s, &tree_argv(m)).await["command"]["id"].as_str().unwrap().to_string();
    assert_tree_running(&e, &id, m).await;
    // The token's expiry passes (as it would after its ttl).
    e.db.with_conn(|c| Ok(c.execute("UPDATE principals SET expires_at = ?1 WHERE id = ?2", rusqlite::params![chrono::Utc::now().timestamp() - 1, pid])?))
        .unwrap();
    let (st, _, _) = call(&e.app, "GET", "/api/sandbox/bg", Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK);
    let j = e.mgr.list(None).into_iter().find(|c| c.id == id).unwrap();
    assert_eq!(j.stopped_by, Some(StopCause::Expired), "the poll did not stop the expired agent's command: {:?}", j);
    let j = wait_mgr(&e, &id, &[BgState::Stopped, BgState::Failed, BgState::Exited], 30).await;
    assert_eq!(j.state, BgState::Stopped, "{:?}", j);
    assert_eq!(wait_count(m, |n| n == 0, 10).await, 0, "the expired agent's command outlived its token");
    let rows: Vec<Value> = e.db.list_journal().unwrap().into_iter().filter(|r| r["tool"] == BG_TOOL).collect();
    let r = journal_results(&rows, "stopped");
    assert_eq!(r.len(), 1, "{rows:?}");
    assert_eq!(r[0]["stopped_by"], "expired", "{:?}", r[0]);
    assert!(e.db.list_audit_log().unwrap().iter().any(|a| a["outcome"] == "stopped_expired"));
}

/// Guard (#73): an agent that has used all its calls can still stop its own
/// running command (stop is never charged or refused for budget), and the
/// command really ends.
#[tokio::test]
async fn out_of_calls_agent_can_stop_its_own_command() {
    if !real_sandbox() {
        return;
    }
    let e = env();
    let s = session(&e);
    let (tok, _) = issue(
        &e,
        json!({ "agent_id": "budget", "session_id": s, "caps": ["sandbox.exec"], "max_sandbox_mode": "workspace_write", "max_calls": 2 }),
    )
    .await;
    let m = marker();
    let id = agent_spawn(&e, &tok, &s, &tree_argv(m)).await["command"]["id"].as_str().unwrap().to_string();
    assert_eq!(used_calls(&e, "budget"), 2);
    let (st, _, text) = call(&e.app, "POST", "/api/sandbox/bg/spawn", Some(&tok), Some(spawn_body(&s, &quick_argv(), "workspace_write"))).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS, "control: the budget is used up: {text}");
    assert_tree_running(&e, &id, m).await;
    let (st, v, text) = call(&e.app, "POST", "/api/sandbox/bg/stop", Some(&tok), Some(json!({ "id": id }))).await;
    assert_eq!(st, StatusCode::OK, "an agent out of calls could not stop its own command: {text}");
    assert!(matches!(v["command"]["state"].as_str(), Some("stopping") | Some("stopped")), "{text}");
    let j = wait_mgr(&e, &id, &[BgState::Stopped, BgState::Failed, BgState::Exited], 30).await;
    assert_eq!(j.state, BgState::Stopped, "{:?}", j);
    assert_eq!(wait_count(m, |n| n == 0, 10).await, 0, "the command outlived its stop");
    assert_eq!(used_calls(&e, "budget"), 2, "the stop was charged");
}

/// A running job for `principal` (with `ancestors`), inserted directly.
fn fake_job(mgr: &BgProcessManager, id: &str, principal: Option<&str>, ancestors: &[&str]) -> Arc<AtomicBool> {
    let cancel = Arc::new(AtomicBool::new(false));
    let v = BgView {
        id: id.into(),
        session_id: id.into(),
        argv: vec![],
        state: BgState::Starting,
        exit_code: None,
        stdout: String::new(),
        stderr: String::new(),
        started_at: String::new(),
        finished_at: None,
        timeout_secs: 1,
        sandbox_mode: SandboxMode::WorkspaceWrite,
        actor: "x".into(),
        gatelog_run_id: String::new(),
        gatelog_step: None,
        outcome_recorded: None,
        reason: String::new(),
        network: "none",
        principal_id: principal.map(String::from),
        stopped_by: None,
    };
    mgr.reserve(v, ancestors.iter().map(|a| a.to_string()).collect(), cancel.clone(), OutputTail::new(16)).unwrap();
    mgr.update(id, |j| j.view.state = BgState::Running);
    cancel
}

/// Guard (#73, in-process cascade): revoking a principal stops the jobs of
/// that principal and of every helper below it (by recorded lineage), and
/// no other job: not its parent's, a sibling's, another agent's or the
/// owner's.
#[test]
fn stop_subtree_reaches_every_helper_below_and_nothing_else() {
    let mgr = BgProcessManager::new();
    let lead = fake_job(&mgr, "lead", Some("L"), &[]);
    let helper = fake_job(&mgr, "helper", Some("H"), &["L"]);
    let grand = fake_job(&mgr, "grand", Some("G"), &["H", "L"]);
    let sibling = fake_job(&mgr, "sibling", Some("S"), &["L"]);
    let other = fake_job(&mgr, "other", Some("O"), &[]);
    let owner = fake_job(&mgr, "owner", None, &[]);
    let mut got: Vec<String> = mgr.stop_subtree("H", StopCause::Revoked).into_iter().map(|v| v.id).collect();
    got.sort();
    assert_eq!(got, vec!["grand", "helper"]);
    assert!(helper.load(Ordering::SeqCst) && grand.load(Ordering::SeqCst));
    assert!(!lead.load(Ordering::SeqCst) && !sibling.load(Ordering::SeqCst), "the parent's or a sibling's job was stopped");
    let mut got: Vec<String> = mgr.stop_subtree("L", StopCause::Revoked).into_iter().map(|v| v.id).collect();
    got.sort();
    assert_eq!(got, vec!["lead", "sibling"], "already-stopped jobs are reported once");
    assert!(!other.load(Ordering::SeqCst) && !owner.load(Ordering::SeqCst), "another agent's or the owner's job was stopped");
    let g = mgr.list(None).into_iter().find(|v| v.id == "grand").unwrap();
    assert_eq!((g.state, g.stopped_by), (BgState::Stopping, Some(StopCause::Revoked)));
}

/// Guard (#73, database check): `reap` stops a job whose agent, or an
/// agent above it, is revoked in the database (as by another process) and
/// one whose agent has expired; a live agent's and the owner's jobs keep
/// running. The audit log names the cause.
#[tokio::test]
async fn reap_stops_revoked_and_expired_agents_jobs() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let (lead, lead_id) = issue(
        &e,
        json!({ "agent_id": "lead", "session_id": s, "caps": ["sandbox.exec", "agents.delegate"], "max_sandbox_mode": "workspace_write", "max_depth": 1 }),
    )
    .await;
    let (_, helper_id) = delegate(&e, &lead, json!({ "caps": ["sandbox.exec"], "max_sandbox_mode": "workspace_write" })).await;
    let (_, exp_id) = issue(&e, json!({ "agent_id": "exp", "session_id": s, "caps": ["sandbox.exec"] })).await;
    let (_, live_id) = issue(&e, json!({ "agent_id": "live", "session_id": s, "caps": ["sandbox.exec"] })).await;
    let helper_job = fake_job(&e.mgr, "helper", Some(&helper_id), &[&lead_id]);
    let exp_job = fake_job(&e.mgr, "exp", Some(&exp_id), &[]);
    let live_job = fake_job(&e.mgr, "live", Some(&live_id), &[]);
    let owner_job = fake_job(&e.mgr, "owner", None, &[]);
    assert!(e.mgr.reap(&e.db).is_empty(), "control: nothing to reap yet");

    // Only the parent row is marked (no cascade in the database), so the
    // helper's job is found through its recorded ancestors.
    let now = chrono::Utc::now().timestamp();
    e.db.with_conn(|c| Ok(c.execute("UPDATE principals SET revoked_at = ?1 WHERE id = ?2", rusqlite::params![now, lead_id])?)).unwrap();
    e.db.with_conn(|c| Ok(c.execute("UPDATE principals SET expires_at = ?1 WHERE id = ?2", rusqlite::params![now - 1, exp_id])?)).unwrap();
    let mut got: Vec<(String, Option<StopCause>)> = e.mgr.reap(&e.db).into_iter().map(|v| (v.id, v.stopped_by)).collect();
    got.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(got, vec![("exp".to_string(), Some(StopCause::Expired)), ("helper".to_string(), Some(StopCause::Revoked))]);
    assert!(helper_job.load(Ordering::SeqCst) && exp_job.load(Ordering::SeqCst));
    assert!(!live_job.load(Ordering::SeqCst) && !owner_job.load(Ordering::SeqCst));
    let audit = e.db.list_audit_log().unwrap();
    assert!(audit.iter().any(|a| a["outcome"] == "stopped_revoked") && audit.iter().any(|a| a["outcome"] == "stopped_expired"));
    assert!(e.mgr.reap(&e.db).is_empty(), "a job was reaped twice");
}

/// Guard (#73): the periodic reaper stops a revoked agent's job with no
/// request at all (revoked with `principal::revoke`, as `harnessd` from
/// another process would).
#[tokio::test]
async fn reaper_stops_jobs_without_any_request() {
    label_sandboxed();
    let e = env();
    let s = session(&e);
    let (_, pid) = issue(&e, json!({ "agent_id": "bg", "session_id": s, "caps": ["sandbox.exec"] })).await;
    let job = fake_job(&e.mgr, "job", Some(&pid), &[]);
    let reaper = e.mgr.spawn_reaper(e.db.clone(), Duration::from_millis(50));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!job.load(Ordering::SeqCst), "control: a live agent's job was stopped");
    assert!(crate::principal::revoke(&e.db, &pid).unwrap());
    let t = Instant::now();
    while !job.load(Ordering::SeqCst) && t.elapsed() < Duration::from_secs(5) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    reaper.abort();
    assert!(job.load(Ordering::SeqCst), "the reaper did not stop the revoked agent's job");
}

/// Waits until `tree_argv(m)` (command `id`) runs with its child; on
/// failure shows the command's state and output.
async fn assert_tree_running(e: &Env, id: &str, m: u32) {
    let n = wait_count(m, |n| n >= 2, 60).await;
    let view = e.mgr.list(None).into_iter().find(|c| c.id == id);
    assert_eq!(n, 2, "command {id} and its child are not both running: {:?}", view);
}
