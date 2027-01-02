//! The switch and the check before a run, on a project and a program that are
//! made for each test. No program named here is ever started.

use super::*;
use crate::principal::{DeviceScope, IssueDevice, Principal, AGENT_ROUTES};
use axum::body::Body;
use axum::http::Request;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootAGENTruncheckTOKEN0123456789abcdef";
const SWITCH: &str = "/api/agents/external/runs/switch";
const CHECK: &str = "/api/agents/external/runs/check";

fn state(dir: &Path) -> AppState {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.to_path_buf();
    cfg.db_path = dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    AppState {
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

fn git(folder: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(folder)
        .args(["-c", "user.name=t", "-c", "user.email=t@t.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// A gateway with a project that has one commit, a program, and the switch on.
struct Env {
    dir: tempfile::TempDir,
    state: AppState,
    program: PathBuf,
}

impl Env {
    fn new() -> Env {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path());
        let workspace = dir.path().join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        git(&workspace, &["init", "-q"]);
        git(&workspace, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let program = dir.path().join("agent.bin");
        std::fs::write(&program, b"version one").unwrap();
        set_switch(&state.db, "owner", true).unwrap();
        Env { dir, state, program }
    }

    /// A model on this computer.
    fn ask(&self) -> Value {
        json!({ "program": self.program, "provider": "ollama", "model_id": "m", "local_only": true })
    }

    fn checks(&self, ask: Value) -> Result<Checked, Refused> {
        checks(&self.state, &serde_json::from_value(ask).unwrap(), None, sandbox(), None)
    }

    fn refusal(&self, ask: Value) -> (&'static str, String) {
        let no = self.checks(ask).expect_err("refused");
        (no.code, no.message)
    }

    /// Rows and folders a check must not make.
    fn footprint(&self) -> (usize, Vec<i64>, bool) {
        let counts = ["agent_runs", "principals", "agent_worktrees"].map(|table| {
            self.state
                .db
                .with_conn(|c| Ok(c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?))
                .unwrap()
        });
        let audit = self.state.db.list_audit_log().unwrap().len();
        let folders = self.dir.path().join("workspace").join(".harness-worktrees").exists()
            || self.dir.path().join("agent-homes").exists();
        (audit, counts.to_vec(), folders)
    }
}

fn sandbox() -> SandboxTierInfo {
    let mut tier = crate::sandbox::fallback_tier_for_test();
    tier.filesystem_confined = true;
    tier.network_isolated = true;
    tier
}

fn with(mut ask: Value, field: &str, value: Value) -> Value {
    ask[field] = value;
    ask
}

async fn call(
    app: &Router,
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri).header("host", "127.0.0.1:7700");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let request = match body {
        Some(body) => request.header("content-type", "application/json").body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    };
    let response = app.clone().oneshot(request.unwrap()).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[test]
fn a_run_that_passes_is_shown_as_it_would_start_and_leaves_nothing() {
    let env = Env::new();
    let before = env.footprint();
    let run = env.checks(env.ask()).unwrap();
    assert!(run.program.is_absolute() && run.program.ends_with("agent.bin"));
    assert!(run.folder.ends_with("workspace"));
    assert_eq!((run.level.as_str(), run.held_by, run.price.is_none()), ("local_only", None, true));
    let owners = RunLimits::from_env().unwrap();
    assert_eq!(run.limits.calls(), owners.max_steps.min(40));
    assert_eq!(run.max_usd, owners.max_usd);
    // The same again is the same, and a lower limit is kept.
    assert_eq!(env.checks(env.ask()).unwrap().seen, run.seen);
    let lower = with(with(env.ask(), "calls", json!(1)), "max_usd", json!(0.0));
    let lower = env.checks(lower).unwrap();
    assert_eq!((lower.limits.calls(), lower.max_usd), (1, 0.0));
    let higher = env.checks(with(env.ask(), "calls", json!(200))).unwrap();
    assert_eq!(higher.limits.calls(), owners.max_steps.min(200));
    assert_eq!(env.footprint(), before);
}

#[test]
fn a_change_to_the_program_the_project_or_the_request_changes_what_was_seen() {
    let env = Env::new();
    let first = env.checks(env.ask()).unwrap().seen;
    let again = |seen: &str| {
        let ask = serde_json::from_value(env.ask()).unwrap();
        checks(&env.state, &ask, None, sandbox(), Some(seen))
    };
    assert!(again(&first).is_ok());
    let other = env.checks(with(env.ask(), "args", json!(["-v"]))).unwrap().seen;
    assert_ne!(other, first);

    // The same size and, as near as it can be set, the same time.
    let changed = std::fs::metadata(&env.program).unwrap().modified().unwrap();
    std::fs::write(&env.program, b"version two").unwrap();
    std::fs::File::options().write(true).open(&env.program).unwrap().set_modified(changed).unwrap();
    assert_eq!(again(&first).unwrap_err().code, "changed");

    let second = env.checks(env.ask()).unwrap().seen;
    git(&env.dir.path().join("workspace"), &["commit", "-q", "--allow-empty", "-m", "second"]);
    assert_eq!(again(&second).unwrap_err().code, "changed");
}

#[test]
fn each_check_refuses_with_its_reason_and_leaves_nothing() {
    let env = Env::new();
    let ask = |field: &str, value: Value| with(env.ask(), field, value);
    let before = env.footprint();
    for (body, code) in [
        (ask("provider", json!("nobody")), "body"),
        (ask("provider", json!("openai_compat")), "body"),
        (ask("model_id", json!(" ")), "body"),
        (ask("args", json!(vec!["a"; MOST_ARGS + 1])), "body"),
        (ask("args", json!(["x".repeat(MOST_ARG_BYTES + 1)])), "body"),
        (ask("args", json!(["a\u{0}b"])), "body"),
        (ask("minutes", json!(0)), "body"),
        (ask("max_usd", json!(-1.0)), "body"),
        (ask("program", json!("agent.bin")), "program"),
        (ask("program", json!(env.dir.path().join("missing"))), "program"),
        (ask("program", json!(env.dir.path())), "program"),
    ] {
        assert_eq!(env.refusal(body.clone()).0, code, "{body}");
    }
    let parsed = serde_json::from_value(env.ask()).unwrap();
    let busy = checks(&env.state, &parsed, Some("A run is going."), sandbox(), None).unwrap_err();
    assert_eq!((busy.code, busy.message.as_str()), ("busy", "A run is going."));
    let mut open = sandbox();
    open.network_isolated = false;
    for tier in [open, crate::sandbox::fallback_tier_for_test()] {
        let no = checks(&env.state, &parsed, None, tier, None).unwrap_err();
        assert_eq!((no.code, no.message.as_str()), ("sandbox", NO_SANDBOX));
    }
    assert_eq!(env.footprint(), before);
}

#[test]
fn a_project_with_no_commit_or_no_repository_is_refused() {
    let env = Env::new();
    let workspace = env.dir.path().join("workspace");
    std::fs::rename(workspace.join(".git"), env.dir.path().join("set-aside")).unwrap();
    assert_eq!(env.refusal(env.ask()), ("folder", NOT_A_REPOSITORY.to_string()));
    git(&workspace, &["init", "-q"]);
    assert_eq!(env.refusal(env.ask()), ("folder", NO_COMMIT.to_string()));

    let dir = tempfile::tempdir().unwrap();
    let bare = state(dir.path());
    set_switch(&bare.db, "owner", true).unwrap();
    let parsed = serde_json::from_value(env.ask()).unwrap();
    let no = checks(&bare, &parsed, None, sandbox(), None).unwrap_err();
    assert_eq!((no.code, no.message.as_str()), ("folder", NO_FOLDER));
}

#[test]
fn a_program_larger_than_the_limit_is_not_read() {
    let env = Env::new();
    assert!(content(&env.program, 11).is_ok());
    let no = content(&env.program, 10).unwrap_err();
    assert_eq!((no.code, no.message.as_str()), ("program", TOO_LARGE));
}

#[cfg(unix)]
#[test]
fn a_link_is_followed_to_the_program_it_leads_to() {
    let env = Env::new();
    let link = env.dir.path().join("link");
    std::os::unix::fs::symlink("agent.bin", &link).unwrap();
    let run = env.checks(with(env.ask(), "program", json!(link))).unwrap();
    assert!(run.program.ends_with("agent.bin"), "{:?}", run.program);
    assert_eq!(run.seen, env.checks(env.ask()).unwrap().seen);
    let round = env.dir.path().join("round");
    std::os::unix::fs::symlink(&round, &round).unwrap();
    assert_eq!(env.refusal(with(env.ask(), "program", json!(round))).1, TOO_MANY_LINKS);
}

#[cfg(windows)]
#[test]
fn a_share_or_a_device_is_refused_by_its_name() {
    let env = Env::new();
    for named in
        [r"\\server\share\agent.exe", r"\\?\UNC\server\share\agent.exe", "//server/share/a", r"\\.\pipe\a"]
    {
        assert_eq!(env.refusal(with(env.ask(), "program", json!(named))).1, ON_A_SHARE, "{named}");
    }
    assert!(!names_a_share(Path::new(r"\\?\C:\tools\agent.exe")));
    assert!(!names_a_share(Path::new(r"C:\tools\agent.exe")));
}

#[test]
fn local_only_and_airplane_mode_refuse_a_model_that_is_not_here() {
    let env = Env::new();
    let away = with(with(env.ask(), "provider", json!("claude")), "paid", json!(true));
    let own = env.checks(away.clone()).unwrap_err();
    assert_eq!((own.status, own.code), (StatusCode::FORBIDDEN, "privacy"));

    let open = with(away, "local_only", json!(false));
    for (key, names) in [
        (crate::privacy::LOCK_SETTING_KEY, "Local Only is on"),
        (crate::privacy::AIRPLANE_SETTING_KEY, "Airplane Mode is on"),
    ] {
        env.state.db.set_setting(key, &json!({ "enabled": true }), true).unwrap();
        let no = env.checks(open.clone()).unwrap_err();
        assert_eq!(no.code, "privacy");
        assert!(no.message.contains(names), "{}", no.message);
        // A model here is allowed, and the level in force is shown.
        let run = env.checks(with(env.ask(), "local_only", json!(false))).unwrap();
        assert_eq!(run.level, "local_only");
        assert!(run.held_by.is_some());
        env.state.db.set_setting(key, &json!({ "enabled": false }), true).unwrap();
    }
}

#[test]
fn a_model_that_costs_money_needs_the_tick_the_general_switch_and_a_price() {
    let env = Env::new();
    let ask = with(with(env.ask(), "provider", json!("claude")), "local_only", json!(false));
    let ask = with(ask, "model_id", json!("claude-sonnet-5-5"));
    assert_eq!(env.refusal(ask.clone()), ("paid", NOT_TICKED.to_string()));
    let ticked = with(ask, "paid", json!(true));
    assert_eq!(env.refusal(ticked.clone()), ("paid", PAID_OFF.to_string()));
    env.state.db.set_setting("model_picker.allow_paid", &json!(true), true).unwrap();
    let (code, why) = env.refusal(with(ticked, "model_id", json!("a-model-with-no-price")));
    assert_eq!(code, "price");
    assert!(why.contains("No price is on file"), "{why}");
}

#[tokio::test]
async fn the_switch_is_off_until_the_owner_turns_it_on_and_each_change_is_recorded() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let app = crate::api::build_router(st.clone());
    let (code, body) = call(&app, "GET", SWITCH, Some(ROOT), None).await;
    assert_eq!((code, body), (StatusCode::OK, json!({ "on": false })));
    for on in [true, false] {
        let (code, body) = call(&app, "PUT", SWITCH, Some(ROOT), Some(json!({ "on": on }))).await;
        assert_eq!((code, body), (StatusCode::OK, json!({ "on": on })));
    }
    let rows: Vec<Value> =
        st.db.list_audit_log().unwrap().into_iter().filter(|r| r["tool_name"] == SWITCH_AUDIT).collect();
    let mut told: Vec<&str> = rows.iter().filter_map(|r| r["outcome"].as_str()).collect();
    told.sort_unstable();
    assert_eq!(told, ["off", "on"]);
    assert!(rows.iter().all(|r| r["actor"] == "owner"), "{rows:?}");

    st.db.set_setting(SWITCH_KEY, &json!("yes"), true).unwrap();
    let (code, body) = call(&app, "GET", SWITCH, Some(ROOT), None).await;
    assert_eq!((code, &body["on"], &body["unreadable"]), (StatusCode::OK, &json!(false), &json!(true)));
    let (code, body) = call(&app, "PUT", SWITCH, Some(ROOT), Some(json!({ "on": true, "actor": "x" }))).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().unwrap().contains("actor"), "{body}");
}

#[test]
fn a_switch_that_is_off_refuses_the_check_and_without_the_audit_log_it_stays_off() {
    let env = Env::new();
    set_switch(&env.state.db, "owner", false).unwrap();
    assert_eq!(env.refusal(env.ask()), ("off", OFF.to_string()));
    env.state
        .db
        .with_conn(|c| {
            Ok(c.execute_batch(
                "CREATE TRIGGER no_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'no'); END;",
            )?)
        })
        .unwrap();
    assert!(set_switch(&env.state.db, "owner", true).is_err());
    assert_eq!(read_switch(&env.state.db), (false, false));
}

#[tokio::test]
async fn the_check_route_answers_and_refuses_an_unknown_field_by_name() {
    let env = Env::new();
    let app = crate::api::build_router(env.state.clone());
    let (code, body) =
        call(&app, "POST", CHECK, Some(ROOT), Some(with(env.ask(), "shell", json!(true)))).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().unwrap().contains("shell"), "{body}");

    let (code, body) = call(&app, "POST", CHECK, Some(ROOT), Some(env.ask())).await;
    let tier = active_sandbox_tier();
    if tier.filesystem_confined && tier.network_isolated {
        assert_eq!(code, StatusCode::OK, "{body}");
        assert_eq!(body["notes"], json!([ONLY_THE_COMMIT]));
        assert_eq!(body["costs_money"], json!(false));
        assert_eq!(body["seen"].as_str().map(str::len), Some(64));
    } else {
        assert_eq!((code, &body["refused"]), (StatusCode::CONFLICT, &json!("sandbox")), "{body}");
    }
}

#[tokio::test]
async fn every_route_is_for_the_owner_only() {
    assert!(AGENT_ROUTES.iter().all(|r| !r.path.starts_with("/api/agents/external")));
    let env = Env::new();
    set_switch(&env.state.db, "owner", false).unwrap();
    let app = crate::api::build_router(env.state.clone());
    let session = env
        .state
        .db
        .create_session("a", "local_only", "m", "ollama", "balanced", "plain", "llamacpp_local")
        .unwrap()
        .id;
    let (code, agent) = call(
        &app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({ "agent_id": "coder", "session_id": session, "caps": ["tools.call"], "max_sandbox_mode": "workspace_write" })),
    )
    .await;
    assert_eq!(code, StatusCode::CREATED, "{agent}");
    let agent = agent["token"].as_str().unwrap().to_string();
    let phone = IssueDevice {
        name: "phone".into(),
        scopes: vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals],
        ttl_days: None,
    };
    let (device, phone) = crate::principal::issue_device(&env.state.db, &phone).unwrap();

    let routes_here = [
        ("GET", SWITCH, None),
        ("PUT", SWITCH, Some(json!({ "on": true }))),
        ("POST", CHECK, Some(env.ask())),
    ];
    for (method, uri, body) in &routes_here {
        let (code, _) = call(&app, method, uri, None, body.clone()).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED, "{method} {uri}");
        let (code, said) = call(&app, method, uri, Some(&agent), body.clone()).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{method} {uri}: {said}");
        let (code, said) = call(&app, method, uri, Some(&phone), body.clone()).await;
        assert!(matches!(code, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN), "{method} {uri}: {said}");
        // The handler itself refuses a phone too, without the middleware.
        let bare = Router::new().nest(
            "/api",
            routes().layer(axum::Extension(Principal::Device(device.clone()))).with_state(env.state.clone()),
        );
        let (code, said) = call(&bare, method, uri, None, body.clone()).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{method} {uri}: {said}");
    }
    assert_eq!(read_switch(&env.state.db), (false, false));
}
