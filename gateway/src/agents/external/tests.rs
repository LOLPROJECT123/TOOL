//! Pi availability: owner-only, never runnable, probe gets no secrets.
//! Each guard has a test that fails when the guard is removed (mutation
//! table in the PR description).

use super::*;
use crate::principal::{AgentPrincipal, OwnerPrincipal, Principal, AGENT_ROUTES};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootEXTERNALpiprobetoken0123456789abcdef";
const ROUTE: &str = "/api/agents/external/adapters";

fn state(dir: &Path) -> crate::api::AppState {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.to_path_buf();
    cfg.db_path = dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    crate::api::AppState {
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
    }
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
    let bytes = axum::body::to_bytes(res.into_body(), 4 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null), text)
}

async fn agent_token(app: &Router, st: &crate::api::AppState) -> String {
    let session = st.db.create_session("pi", "local_only", "m", "ollama", "balanced", "plain", "llamacpp_local").unwrap().id;
    let (code, v, body) = call(
        app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({
            "agent_id": "coder",
            "session_id": session,
            "caps": ["tools.call", "sandbox.exec", "inbox.cards"],
            "max_sandbox_mode": "workspace_write"
        })),
    )
    .await;
    assert_eq!(code, StatusCode::CREATED, "{body}");
    v["token"].as_str().unwrap().to_string()
}

fn agent_principal() -> Principal {
    Principal::Agent(AgentPrincipal {
        id: "p1".into(),
        agent_id: "coder".into(),
        session_id: "s1".into(),
        caps: vec![crate::principal::Cap::ToolsCall, crate::principal::Cap::SandboxExec, crate::principal::Cap::InboxCards],
        max_sandbox_mode: SandboxMode::WorkspaceWrite,
        expires_at: i64::MAX,
    })
}

fn assert_not_runnable(v: &Value) {
    let adapters = v["adapters"].as_array().expect("adapters list");
    assert_eq!(adapters.len(), 1, "only Pi is described: {v}");
    let a = &adapters[0];
    assert_eq!(a["adapter"]["id"], "pi");
    assert_eq!(a["adapter"]["npm_package"], PI_NPM_PACKAGE);
    assert_eq!(a["availability"]["runnable"], Value::Bool(false), "{v}");
    assert!(!a["availability"]["reasons"].as_array().unwrap().is_empty());
}

/// Agents get 403 through the real router (auth middleware included),
/// with and without a probe; the owner gets the description.
#[tokio::test]
async fn agent_is_refused_through_the_router() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let app = crate::api::build_router(st.clone());
    let agent = agent_token(&app, &st).await;
    for uri in [ROUTE.to_string(), format!("{ROUTE}?probe=true")] {
        let (code, _, body) = call(&app, "GET", &uri, Some(&agent), None).await;
        assert_eq!(code, StatusCode::FORBIDDEN, "{uri}: {body}");
    }
    let (code, _, _) = call(&app, "GET", ROUTE, None, None).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
    let (code, v, body) = call(&app, "GET", ROUTE, Some(ROOT), None).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_not_runnable(&v);
    assert!(v["adapters"][0]["availability"]["probe"].is_null(), "no probe unless asked");
}

/// The handler itself refuses agents (`OwnerOnly`), not only the middleware
/// allowlist: mounted without the middleware, an agent principal still gets 403.
#[tokio::test]
async fn owner_only_without_middleware() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let as_agent = routes().layer(axum::Extension(agent_principal())).with_state(st.clone());
    let as_agent = Router::new().nest("/api", as_agent);
    let (code, _, body) = call(&as_agent, "GET", ROUTE, None, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{body}");
    let (code, _, body) = call(&as_agent, "GET", &format!("{ROUTE}?probe=true"), None, None).await;
    assert_eq!(code, StatusCode::FORBIDDEN, "{body}");

    let owner = Principal::Owner(OwnerPrincipal { session_id: None });
    let as_owner = Router::new().nest("/api", routes().layer(axum::Extension(owner)).with_state(st));
    let (code, v, body) = call(&as_owner, "GET", ROUTE, None, None).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_not_runnable(&v);
}

/// No agent route reaches external agents, and there is no launch route.
#[tokio::test]
async fn not_an_agent_route_and_no_launch_route() {
    assert!(AGENT_ROUTES.iter().all(|r| !r.path.starts_with("/api/agents/external")));
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(state(dir.path()));
    let (code, _, body) = call(
        &app,
        "POST",
        "/api/agents/external/launch",
        Some(ROOT),
        Some(json!({ "adapter_id": "pi", "session_id": "s", "provider": "ollama", "model_id": "m", "local_only": false })),
    )
    .await;
    assert!(matches!(code, StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED), "{code}: {body}");
}

/// Never runnable: not on any tier, not even after a probe that worked.
#[test]
fn never_runnable_even_after_a_successful_probe() {
    let mut confined = crate::sandbox::fallback_tier_for_test();
    confined.filesystem_confined = true;
    confined.network_isolated = true;
    let ok_probe = ProbeReport {
        command: "pi --version".into(),
        started: true,
        exit_code: Some(0),
        timed_out: false,
        stdout: "0.1.0".into(),
        stderr: String::new(),
        error: None,
        sandbox: confined.clone(),
        note: PROBE_NOTE,
    };
    for tier in [confined.clone(), crate::sandbox::fallback_tier_for_test()] {
        for probe in [None, Some(ok_probe.clone())] {
            let a = availability(&tier, probe);
            assert!(!a.runnable);
            assert!(a.reasons.iter().any(|r| r.contains("does not start Pi")));
        }
    }
    let fallback = availability(&crate::sandbox::fallback_tier_for_test(), None);
    assert!(fallback.reasons.iter().any(|r| r.contains("no OS sandbox")));
}

/// The probe passes no environment of its own, needs the OS sandbox, and
/// uses a gateway-owned home (not the workspace or the user's profile).
#[test]
fn probe_options_carry_no_environment() {
    let dir = tempfile::tempdir().unwrap();
    let home = agent_home_dir(dir.path(), "x").unwrap();
    let o = probe_options(home.clone());
    assert!(o.env.is_empty());
    assert!(o.require_confinement);
    assert_eq!(o.home.as_deref(), Some(home.as_path()));
    assert_eq!(o.timeout, PROBE_TIMEOUT);
}

/// Inside the sandbox the probe's environment holds no secret, no gateway
/// token, and no model routing (no proxy or base-URL variables). Checked on
/// the raw output, before any redaction.
#[tokio::test]
async fn probe_environment_has_no_secret_or_token() {
    const SENTINEL: &str = "sentinel-value-must-not-reach-the-probe-9f3c";
    std::env::set_var("HARNESS_PROBE_LEAK_TEST_TOKEN", SENTINEL);
    std::env::set_var("PROBE_LEAK_TEST_OPENAI_API_KEY", SENTINEL);
    let dir = tempfile::tempdir().unwrap();
    #[cfg(target_os = "windows")]
    let argv: &[&str] = &["cmd", "/C", "set"];
    #[cfg(not(target_os = "windows"))]
    let argv: &[&str] = &["env"];
    let res = run_probe_raw(dir.path(), argv).await;
    if !active_sandbox_tier().filesystem_confined {
        let e = res.err().expect("no OS sandbox: nothing runs");
        assert!(e.contains("no OS sandbox"), "{e}");
        eprintln!("skipped environment dump: no OS sandbox on this host");
        return;
    }
    let out = res.expect("env dump runs in the sandbox");
    assert_eq!(out.exit_code, Some(0), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(!text.is_empty());
    assert!(!text.contains(SENTINEL), "secret leaked into the probe:\n{text}");
    assert!(!text.contains(ROOT));
    for line in text.lines() {
        let name = line.split('=').next().unwrap_or("").to_ascii_uppercase();
        assert!(
            !(name.ends_with("_TOKEN") || name.ends_with("_KEY") || name.contains("SECRET") || name.contains("PASSWORD")),
            "secret-looking variable in the probe: {line}"
        );
        for banned in ["OPENAI_BASE_URL", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "PI_OFFLINE"] {
            assert_ne!(name, banned, "routing variable in the probe: {line}");
        }
    }
}

/// The owner's probe really runs `pi --version` through the sandbox (or is
/// refused) and the answer still says not runnable.
#[tokio::test]
async fn owner_probe_reports_and_stays_not_runnable() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(state(dir.path()));
    let (code, v, body) = call(&app, "GET", &format!("{ROUTE}?probe=true"), Some(ROOT), None).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    assert_not_runnable(&v);
    let p = &v["adapters"][0]["availability"]["probe"];
    assert_eq!(p["command"], "pi --version");
    eprintln!("probe on this host: {p}");
    if p["started"] == Value::Bool(false) {
        assert!(p["error"].as_str().is_some_and(|e| !e.is_empty()), "{p}");
    }
    assert!(!body.contains(ROOT));
}

/// Without an OS sandbox the probe never starts anything.
#[tokio::test]
async fn probe_is_refused_without_an_os_sandbox() {
    crate::sandbox::set_tier_override_for_test(Some(crate::sandbox::fallback_tier_for_test()));
    let dir = tempfile::tempdir().unwrap();
    let p = probe_pi(dir.path()).await;
    crate::sandbox::set_tier_override_for_test(None);
    assert!(!p.started);
    assert!(p.error.as_deref().unwrap_or("").contains("no OS sandbox"), "{p:?}");
}
