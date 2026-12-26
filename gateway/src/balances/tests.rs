//! Every request here goes to a stand-in on this computer. No key is real.

use super::fetch::Engine;
use super::parse;
use crate::api::AppState;
use crate::db::Database;
use crate::principal::{AgentPrincipal, OwnerPrincipal, Principal};
use crate::providers::keychain::MemoryFallbackKeychain;
use crate::providers::SecretVault;
use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";
const DEEPSEEK_KEY: &str = "sk-test-deepseek-000000000001";
const ROUTER_KEY: &str = "sk-or-test-router-000000000002";
const OLLAMA_KEY: &str = "test-ollama-cloud-000000000003";
const START: i64 = 1_800_000_000;

const DEEPSEEK_PATH: &str = "/deepseek/user/balance";
const CREDITS_PATH: &str = "/openrouter/api/v1/credits";
const KEY_PATH: &str = "/openrouter/api/v1/key";
const OLLAMA_PATH: &str = "/ollama_cloud/api/balance";

const DEEPSEEK_OK: &str = r#"{"is_available":true,"balance_infos":[
    {"currency":"CNY","total_balance":"110.00","granted_balance":"10.00","topped_up_balance":"100.00"},
    {"currency":"USD","total_balance":"0.123456789012345678","granted_balance":"0","topped_up_balance":"0"}]}"#;
const CREDITS_OK: &str = r#"{"data":{"total_credits":100.000000000000000001,"total_usage":25.75}}"#;
const KEY_OK: &str = r#"{"data":{"label":"k","limit":null,"limit_remaining":null}}"#;
const OLLAMA_OK: &str = r#"{"included":{"balance_usd":12.50,"allowance_usd":20,"period":{"from":"2027-01-01T00:00:00Z","until":"2027-02-01T00:00:00Z"}},"purchased":{"balance_usd":25}}"#;

// ---- stand-in --------------------------------------------------------------

#[derive(Clone)]
struct Reply {
    status: u16,
    body: String,
    headers: Vec<(&'static str, String)>,
    /// Never answers.
    hang: bool,
}

fn ok(body: &str) -> Reply {
    Reply { status: 200, body: body.into(), headers: Vec::new(), hang: false }
}

fn status(status: u16) -> Reply {
    Reply { status, body: r#"{"error":"no"}"#.into(), headers: Vec::new(), hang: false }
}

#[derive(Clone, Default)]
struct StandIn {
    base: String,
    replies: Arc<Mutex<HashMap<String, Reply>>>,
    /// (path, every header value joined)
    seen: Arc<Mutex<Vec<(String, String)>>>,
    /// Runs when a request has arrived, before it is answered.
    on_hit: Arc<Mutex<Option<Box<dyn Fn() + Send>>>>,
}

impl StandIn {
    async fn start() -> StandIn {
        let mut s = StandIn::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        s.base = format!("http://{}", listener.local_addr().unwrap());
        let inner = s.clone();
        let app = Router::new().fallback(move |req: Request<Body>| {
            let s = inner.clone();
            async move {
                let path = req.uri().path().to_string();
                let headers: Vec<String> =
                    req.headers().iter().map(|(k, v)| format!("{k}: {}", String::from_utf8_lossy(v.as_bytes()))).collect();
                s.seen.lock().unwrap().push((path.clone(), format!("{}\n{}", req.uri(), headers.join("\n"))));
                if let Some(f) = s.on_hit.lock().unwrap().as_ref() {
                    f();
                }
                let reply = s.replies.lock().unwrap().get(&path).cloned().unwrap_or_else(|| status(404));
                if reply.hang {
                    std::future::pending::<()>().await;
                }
                let mut res = axum::response::Response::builder().status(reply.status);
                for (k, v) in &reply.headers {
                    res = res.header(*k, v);
                }
                res.body(Body::from(reply.body)).unwrap()
            }
        });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        for (path, body) in
            [(DEEPSEEK_PATH, DEEPSEEK_OK), (CREDITS_PATH, CREDITS_OK), (KEY_PATH, KEY_OK), (OLLAMA_PATH, OLLAMA_OK)]
        {
            s.answer(path, ok(body));
        }
        s
    }

    fn answer(&self, path: &str, reply: Reply) {
        self.replies.lock().unwrap().insert(path.into(), reply);
    }

    fn hits(&self, path: &str) -> usize {
        self.seen.lock().unwrap().iter().filter(|(p, _)| p == path).count()
    }

    fn total(&self) -> usize {
        self.seen.lock().unwrap().len()
    }
}

// ---- gateway ---------------------------------------------------------------

struct Env {
    _dir: tempfile::TempDir,
    state: AppState,
    stand_in: StandIn,
    now: Arc<AtomicI64>,
    engine: Engine,
    /// The module's routes as the owner, with the test's engine.
    app: Router,
}

fn state(dir: &std::path::Path) -> AppState {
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
        vault: SecretVault::with_backend(Arc::new(MemoryFallbackKeychain::default())),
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

fn owner() -> Principal {
    Principal::Owner(OwnerPrincipal { session_id: None })
}

fn engine(stand_in: &StandIn, now: &Arc<AtomicI64>) -> Engine {
    let now = now.clone();
    let mut e = Engine::default();
    e.clock = Arc::new(move || now.load(Ordering::SeqCst));
    // Long, so a busy computer cannot make an answering stand-in look slow.
    e.timeout = Duration::from_secs(60);
    e.stand_in = Some(stand_in.base.clone());
    e
}

fn app_for(state: &AppState, engine: Engine, who: Principal) -> Router {
    super::routes::routes_with(engine).layer(axum::Extension(who)).with_state(state.clone())
}

async fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let state = state(dir.path());
    let stand_in = StandIn::start().await;
    let now = Arc::new(AtomicI64::new(START));
    let engine = engine(&stand_in, &now);
    let app = app_for(&state, engine.clone(), owner());
    Env { _dir: dir, state, stand_in, now, engine, app }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, "127.0.0.1:7700")
        .header(header::AUTHORIZATION, format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header(header::CONTENT_TYPE, "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

impl Env {
    fn keys(&self) {
        self.state.vault.set_key("deepseek", DEEPSEEK_KEY.into());
        self.state.vault.set_key("openrouter", ROUTER_KEY.into());
        self.state.vault.set_key("ollama_cloud", OLLAMA_KEY.into());
    }

    async fn turn(&self, p: &str, enabled: bool) -> Value {
        let (st, v) = call(&self.app, "PUT", &format!("/provider-balances/{p}"), ROOT, Some(json!({ "enabled": enabled }))).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        v
    }

    /// Keys stored and `p` turned on.
    async fn on(&self, p: &str) {
        self.keys();
        self.turn(p, true).await;
    }

    async fn list(&self, query: &str) -> Value {
        let (st, v) = call(&self.app, "GET", &format!("/provider-balances{query}"), ROOT, None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        v
    }

    async fn refresh(&self, p: &str) -> Value {
        let (st, v) = call(&self.app, "POST", &format!("/provider-balances/{p}/refresh"), ROOT, None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        v
    }

    fn pass(&self, secs: i64) {
        self.now.fetch_add(secs, Ordering::SeqCst);
    }

    fn lock(&self, on: bool) {
        self.state.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": on }), true).unwrap();
    }

    fn audit(&self) -> Vec<Value> {
        let mut rows = self.state.db.list_audit_log().unwrap();
        rows.retain(|r| r["tool_name"] == "provider_balances");
        rows
    }
}

fn of<'a>(list: &'a Value, p: &str) -> &'a Value {
    list["providers"].as_array().unwrap().iter().find(|e| e["provider"] == p).unwrap()
}

/// (label, value, unit); a missing value is "?".
fn amounts(entry: &Value) -> Vec<(String, String, String)> {
    entry["amounts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            let s = |k: &str| a[k].as_str().unwrap_or("?").to_string();
            (s("label"), s("value"), s("unit"))
        })
        .collect()
}

fn values(entry: &Value) -> Vec<String> {
    amounts(entry).into_iter().map(|a| a.1).collect()
}

fn state_of(entry: &Value) -> String {
    entry["state"].as_str().unwrap().to_string()
}

// ---- off, owner, turning on -------------------------------------------------

#[tokio::test]
async fn everything_is_off_until_turned_on() {
    let e = env().await;
    e.keys();
    let v = e.list("").await;
    for p in ["deepseek", "openrouter", "ollama_cloud"] {
        assert_eq!(of(&v, p)["enabled"], false);
        assert_eq!(of(&v, p)["key_stored"], true);
        assert_eq!(state_of(of(&v, p)), "Off.");
        e.refresh(p).await;
    }
    assert_eq!(e.stand_in.total(), 0);
}

#[tokio::test]
async fn only_the_owner_may_use_the_routes() {
    let e = env().await;
    e.keys();
    let sid = e.state.db.create_session("c", "api_ok", "m", "claude", "Auto", "Standard", "native").unwrap().id;
    let routes: [(&str, &str, Option<Value>); 3] = [
        ("GET", "/provider-balances", None),
        ("PUT", "/provider-balances/deepseek", Some(json!({ "enabled": true }))),
        ("POST", "/provider-balances/deepseek/refresh", None),
    ];
    // The handlers refuse an agent by themselves.
    let agent = Principal::Agent(AgentPrincipal {
        id: "a".into(),
        agent_id: "helper".into(),
        session_id: sid.clone(),
        caps: Vec::new(),
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    let bare = app_for(&e.state, e.engine.clone(), agent);
    for (method, path, body) in &routes {
        let (st, _) = call(&bare, method, path, ROOT, body.clone()).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path}");
    }
    // And through the whole gateway, with real agent and phone tokens.
    let full = crate::api::build_router(e.state.clone());
    let req: crate::principal::IssueAgent =
        serde_json::from_value(json!({ "agent_id": "helper", "session_id": sid, "caps": ["tools.call"] })).unwrap();
    let agent_token = crate::principal::issue_agent(&e.state.db, &req).unwrap().1;
    let req: crate::principal::IssueDevice =
        serde_json::from_value(json!({ "name": "phone", "scopes": ["read_approvals", "decide_approvals"] })).unwrap();
    let phone_token = crate::principal::issue_device(&e.state.db, &req).unwrap().1;
    for (method, path, body) in &routes {
        for token in [&agent_token, &phone_token] {
            let (st, _) = call(&full, method, &format!("/api{path}"), token, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {path}");
        }
    }
    // Nothing in the body says who is asking.
    let (st, _) = call(&e.app, "PUT", "/provider-balances/deepseek", ROOT, Some(json!({ "enabled": true, "actor": "owner" }))).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(of(&e.list("").await, "deepseek")["enabled"], false);
    assert_eq!(e.stand_in.total(), 0);
    let (st, _) = call(&e.app, "PUT", "/provider-balances/openai", ROOT, Some(json!({ "enabled": true }))).await;
    assert_eq!(st, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn turning_on_says_what_happens_and_is_recorded() {
    let e = env().await;
    e.keys();
    let v = e.turn("openrouter", true).await;
    let says = v["what_on_means"].as_str().unwrap();
    for part in ["openrouter.ai", "\"openrouter\"", "15 minutes", "60 seconds"] {
        assert!(says.contains(part), "{says}");
    }
    assert_eq!(e.stand_in.total(), 0, "turning on asks nobody");
    e.turn("openrouter", false).await;
    let rows = e.audit();
    let said: Vec<String> = rows.iter().map(|r| r["command_or_args"].as_str().unwrap().into()).collect();
    assert!(said.iter().any(|s| s.contains("turn_on")) && said.iter().any(|s| s.contains("turn_off")), "{said:?}");
    assert_eq!(rows[0]["actor"], "owner");
    e.list("").await;
    assert_eq!(e.stand_in.total(), 0);
}

// ---- answers and keys --------------------------------------------------------

#[tokio::test]
async fn each_provider_is_read_exactly_and_gets_only_its_own_key() {
    let e = env().await;
    for p in ["deepseek", "openrouter", "ollama_cloud"] {
        e.on(p).await;
    }
    let v = e.list("").await;
    let row = |l: &str, v: &str, u: &str| (l.to_string(), v.to_string(), u.to_string());
    assert_eq!(
        amounts(of(&v, "deepseek")),
        [row("balance", "110.00", "CNY"), row("balance", "0.123456789012345678", "USD")]
    );
    assert_eq!(amounts(of(&v, "openrouter")), [row("account credits left", "74.250000000000000001", "USD")]);
    assert_eq!(
        amounts(of(&v, "ollama_cloud")),
        [row("included credits left", "12.50", "USD"), row("purchased credits left", "25", "USD")]
    );
    let first = &of(&v, "deepseek")["amounts"][0];
    assert_eq!(first["kind"], "exact");
    assert_eq!(first["source"], "provider reported");
    assert_eq!(first["measured_at"], "2027-01-15T08:00:00Z");
    assert_eq!(state_of(of(&v, "deepseek")), "Up to date.");

    let seen = e.stand_in.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 4);
    for (path, sent) in &seen {
        let mine = match path.as_str() {
            DEEPSEEK_PATH => DEEPSEEK_KEY,
            CREDITS_PATH | KEY_PATH => ROUTER_KEY,
            OLLAMA_PATH => OLLAMA_KEY,
            other => panic!("unexpected request {other}"),
        };
        assert!(sent.contains(&format!("authorization: Bearer {mine}")), "{path}");
        for key in [DEEPSEEK_KEY, ROUTER_KEY, OLLAMA_KEY] {
            assert_eq!(sent.matches(key).count(), usize::from(key == mine), "{path}");
        }
        assert!(!sent.split('\n').next().unwrap().contains(mine), "no key in the address");
    }

    // Each request went through the outgoing-connection check.
    let egress = serde_json::to_string(&e.state.db.list_egress_log().unwrap()).unwrap();
    for host in ["api.deepseek.com", "openrouter.ai", "ollama.com"] {
        assert!(egress.contains(host), "{egress}");
    }
    // No key in any answer, record or table; no amount in the audit log.
    let table: String = e
        .state
        .db
        .with_conn(|c| {
            let mut s = c.prepare("SELECT COALESCE(answer_json,'') || COALESCE(problem,'') || COALESCE(stopped,'') FROM provider_balances")?;
            let rows = s.query_map([], |r| r.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
            Ok(rows.join("\n"))
        })
        .unwrap();
    let audit = serde_json::to_string(&e.audit()).unwrap();
    for key in [DEEPSEEK_KEY, ROUTER_KEY, OLLAMA_KEY] {
        for place in [&v.to_string(), &table, &egress, &audit] {
            assert!(!place.contains(key));
        }
    }
    assert!(!audit.contains("110.00") && !audit.contains("74.25"), "{audit}");

    let latest = super::latest(&e.state.db, "deepseek").unwrap();
    assert_eq!((latest.measured_at, latest.amounts.len()), (START, 2));
    assert!(super::latest(&e.state.db, "openai").is_none());
    assert_eq!(e.stand_in.total(), 4, "latest asks nobody");
}

#[tokio::test]
async fn without_a_stored_key_nothing_is_sent() {
    let e = env().await;
    e.turn("deepseek", true).await;
    let v = e.list("").await;
    assert_eq!(of(&v, "deepseek")["key_stored"], false);
    assert_eq!(state_of(of(&v, "deepseek")), "No key stored.");
    e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 0);
}

/// Runs itself again with the variables set, so no other test sees them.
#[tokio::test]
async fn keys_in_the_environment_are_never_used() {
    const NAME: &str = "balances::tests::keys_in_the_environment_are_never_used";
    if std::env::var("HARNESS_TEST_BALANCE_ENV").is_err() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env("HARNESS_TEST_BALANCE_ENV", "1")
            .env("DEEPSEEK_API_KEY", "sk-test-from-env")
            .env("OPENROUTER_API_KEY", "sk-or-test-from-env")
            .env("OLLAMA_API_KEY", "test-from-env")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let e = env().await;
    assert!(e.state.vault.get_key("deepseek").is_some(), "the variable is set");
    for p in ["deepseek", "openrouter", "ollama_cloud"] {
        e.turn(p, true).await;
        assert_eq!(of(&e.list("").await, p)["key_stored"], false);
        e.refresh(p).await;
    }
    assert_eq!(e.stand_in.total(), 0);
}

// ---- Local Only ----------------------------------------------------------------

#[tokio::test]
async fn local_only_sends_nothing_and_shows_the_last_answer_with_its_age() {
    let e = env().await;
    e.on("deepseek").await;
    e.list("").await;
    assert_eq!(e.stand_in.total(), 1);
    e.lock(true);
    e.pass(3600);
    let v = e.list("").await;
    let d = of(&v, "deepseek");
    assert_eq!(state_of(d), locked_words());
    assert_eq!(d["held"], "local_only");
    assert_eq!((d["old"].as_bool(), d["age_seconds"].as_i64()), (Some(true), Some(3600)));
    assert_eq!(values(d)[0], "110.00");
    e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 1);
    assert!(e.audit().iter().any(|r| r["outcome"] == "denied" && r["reason"] == "Local Only"));
    e.lock(false);
    e.list("").await;
    assert_eq!(e.stand_in.total(), 2);
}

#[tokio::test]
async fn a_local_only_chat_sends_nothing() {
    let e = env().await;
    e.on("deepseek").await;
    let chat = |class: &str| e.state.db.create_session("c", class, "m", "claude", "Auto", "Standard", "native").unwrap().id;
    let unread = super::fetch::words(crate::privacy::Cause::UnreadableChat);
    for (sid, why) in [(chat("local_only"), own_words("local_only")), ("no-such-chat".to_string(), unread)] {
        e.list(&format!("?session={sid}")).await;
        let (st, v) = call(&e.app, "POST", &format!("/provider-balances/deepseek/refresh?session={sid}"), ROOT, None).await;
        assert_eq!(st, StatusCode::OK);
        assert_eq!(state_of(&v), why);
    }
    assert_eq!(e.stand_in.total(), 0);
    e.list(&format!("?session={}", chat("api_ok"))).await;
    assert_eq!(e.stand_in.total(), 1);
    // A chat cannot loosen the gateway's lock.
    e.lock(true);
    e.pass(3600);
    e.list(&format!("?session={}", chat("api_ok"))).await;
    assert_eq!(e.stand_in.total(), 1);
}

#[tokio::test]
async fn linked_devices_and_my_own_computers_ask_no_provider() {
    let e = env().await;
    e.on("deepseek").await;
    for class in ["fleet", "self_hosted"] {
        let sid = e.state.db.create_session("c", class, "m", "claude", "Auto", "Standard", "native").unwrap().id;
        e.list(&format!("?session={sid}")).await;
        let (st, v) = call(&e.app, "POST", &format!("/provider-balances/deepseek/refresh?session={sid}"), ROOT, None).await;
        assert_eq!(st, StatusCode::OK, "{class}");
        assert_eq!(state_of(&v), own_words(class), "{class}");
        assert!(e.audit().iter().any(|r| r["outcome"] == "denied" && r["reason"] == "Privacy level"), "{class}");
        assert_eq!(e.stand_in.total(), 0, "{class}");
    }
}

#[tokio::test]
async fn local_only_turned_on_just_before_the_send_stops_it() {
    let e = env().await;
    e.on("deepseek").await;
    let mut engine = e.engine.clone();
    let db = e.state.db.clone();
    engine.before_send = Some(Arc::new(move || {
        db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    }));
    let app = app_for(&e.state, engine, owner());
    let (st, v) = call(&app, "POST", "/provider-balances/deepseek/refresh", ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(state_of(&v), locked_words());
    assert_eq!(e.stand_in.total(), 0);
}

#[tokio::test]
async fn turning_off_just_before_the_send_stops_it() {
    let e = env().await;
    e.on("deepseek").await;
    let mut engine = e.engine.clone();
    let db = e.state.db.clone();
    engine.before_send = Some(Arc::new(move || {
        super::store::set_enabled(&db, super::Provider::DeepSeek, false).unwrap();
    }));
    let app = app_for(&e.state, engine, owner());
    call(&app, "POST", "/provider-balances/deepseek/refresh", ROOT, None).await;
    assert_eq!(e.stand_in.total(), 0);
}

// ---- the request itself -----------------------------------------------------------

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let e = env().await;
    e.on("deepseek").await;
    let elsewhere = StandIn::start().await;
    elsewhere.answer("/x", ok(DEEPSEEK_OK));
    for code in [301, 302, 307, 308] {
        let mut r = status(code);
        r.headers.push(("location", format!("{}/x", elsewhere.base)));
        e.stand_in.answer(DEEPSEEK_PATH, r);
        let v = e.refresh("deepseek").await;
        assert_eq!(state_of(&v), "DeepSeek sent TOOL elsewhere. TOOL does not follow.");
        assert!(values(&v).is_empty());
        e.pass(60);
    }
    assert_eq!(elsewhere.total(), 0);
}

#[tokio::test]
async fn broken_huge_and_slow_answers_are_unknown_and_keep_the_last_one() {
    let e = env().await;
    e.on("deepseek").await;
    let huge = format!(r#"{{"balance_infos":[{{"currency":"USD","total_balance":"1"}}],"pad":"{}"}}"#, "x".repeat(70_000));
    let bad = [
        ok("not json"),
        ok(r#"{"balance_infos":[]}"#),
        ok(r#"{"balance_infos":[{"currency":"USD","total_balance":1}]}"#),
        ok(r#"{"balance_infos":[{"currency":"USD","total_balance":"-1.00"}]}"#),
        ok(r#"{"balance_infos":[{"currency":"USD","total_balance":"99999999999999999999"}]}"#),
        ok(r#"{"balance_infos":[{"currency":"USD"}]}"#),
        ok(&huge),
        status(500),
    ];
    // With nothing read before, there is no number at all.
    for reply in &bad {
        e.stand_in.answer(DEEPSEEK_PATH, reply.clone());
        let v = e.refresh("deepseek").await;
        assert!(values(&v).is_empty(), "{v}");
        assert!(!matches!(state_of(&v).as_str(), "Up to date." | "Off."), "{v}");
        e.pass(60);
    }
    e.stand_in.answer(DEEPSEEK_PATH, ok(DEEPSEEK_OK));
    e.refresh("deepseek").await;
    for reply in &bad {
        e.pass(60);
        e.stand_in.answer(DEEPSEEK_PATH, reply.clone());
        let v = e.refresh("deepseek").await;
        assert_eq!(values(&v)[0], "110.00", "{v}");
        assert_eq!(v["old"], true, "{v}");
    }
    let mut engine = e.engine.clone();
    engine.timeout = Duration::from_millis(300);
    let app = app_for(&e.state, engine, owner());
    e.stand_in.answer(DEEPSEEK_PATH, Reply { hang: true, ..ok("") });
    e.pass(60);
    let (_, v) = call(&app, "POST", "/provider-balances/deepseek/refresh", ROOT, None).await;
    assert_eq!(state_of(&v), "DeepSeek did not answer in time.");
    assert_eq!(values(&v)[0], "110.00");
}

// ---- how often ------------------------------------------------------------------------

#[tokio::test]
async fn asked_at_most_every_15_minutes_and_refreshed_at_most_every_minute() {
    let e = env().await;
    e.on("deepseek").await;
    e.list("").await;
    e.list("").await;
    assert_eq!(e.stand_in.total(), 1);
    e.pass(899);
    e.list("").await;
    assert_eq!(e.stand_in.total(), 1);
    e.pass(1);
    e.list("").await;
    assert_eq!(e.stand_in.total(), 2);
    e.pass(59);
    e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 2);
    e.pass(1);
    e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 3);
    // The limit is stored, so a restart or turning off and on does not reset it.
    let restarted = app_for(&e.state, engine(&e.stand_in, &e.now), owner());
    call(&restarted, "GET", "/provider-balances", ROOT, None).await;
    e.turn("deepseek", false).await;
    e.turn("deepseek", true).await;
    e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 3);
}

#[tokio::test]
async fn two_requests_at_once_lead_to_one_call() {
    let e = env().await;
    e.on("deepseek").await;
    let (a, b) = tokio::join!(e.list(""), e.list(""));
    assert_eq!(e.stand_in.total(), 1);
    // The one that waited has the answer too.
    for v in [a, b] {
        assert_eq!(values(of(&v, "deepseek"))[0], "110.00");
    }
}

#[tokio::test]
async fn retry_after_is_obeyed() {
    let e = env().await;
    e.on("ollama_cloud").await;
    let mut r = status(429);
    r.headers.push(("retry-after", "3600".into()));
    e.stand_in.answer(OLLAMA_PATH, r);
    let v = e.refresh("ollama_cloud").await;
    assert_eq!(state_of(&v), "Ollama Cloud asked TOOL to wait before asking again.");
    e.stand_in.answer(OLLAMA_PATH, ok(OLLAMA_OK));
    e.pass(3599);
    e.refresh("ollama_cloud").await;
    e.list("").await;
    assert_eq!(e.stand_in.total(), 1);
    e.pass(1);
    e.refresh("ollama_cloud").await;
    assert_eq!(e.stand_in.total(), 2);
}

#[tokio::test]
async fn a_refused_key_stops_asking_until_stored_again_or_turned_on_again() {
    let e = env().await;
    let full = crate::api::build_router(e.state.clone());
    for (code, words) in [(401, "did not accept the key"), (403, "does not let this key read the balance")] {
        e.on("deepseek").await;
        e.pass(900);
        let before = e.stand_in.total();
        e.stand_in.answer(DEEPSEEK_PATH, status(code));
        let v = e.refresh("deepseek").await;
        assert!(state_of(&v).contains(words), "{v}");
        e.stand_in.answer(DEEPSEEK_PATH, ok(DEEPSEEK_OK));
        e.pass(86_400);
        e.refresh("deepseek").await;
        e.list("").await;
        // Kept over a restart.
        let restarted = app_for(&e.state, engine(&e.stand_in, &e.now), owner());
        let (_, v) = call(&restarted, "POST", "/provider-balances/deepseek/refresh", ROOT, None).await;
        assert!(state_of(&v).contains(words), "{v}");
        assert_eq!(e.stand_in.total(), before + 1);
        // Storing the key again, the same one too, starts it.
        let body = json!({ "provider": "deepseek", "api_key": DEEPSEEK_KEY });
        let (st, _) = call(&full, "POST", "/api/providers/key", ROOT, Some(body)).await;
        assert_eq!(st, StatusCode::OK);
        e.refresh("deepseek").await;
        assert_eq!(e.stand_in.total(), before + 2);
        // So does turning it off and on.
        e.stand_in.answer(DEEPSEEK_PATH, status(code));
        e.pass(60);
        e.refresh("deepseek").await;
        e.stand_in.answer(DEEPSEEK_PATH, ok(DEEPSEEK_OK));
        e.turn("deepseek", false).await;
        e.turn("deepseek", true).await;
        e.pass(60);
        assert_eq!(state_of(&e.refresh("deepseek").await), "Up to date.");
    }
    assert!(e.audit().iter().any(|r| r["outcome"] == "denied"));
}

#[tokio::test]
async fn a_new_key_forgets_the_old_answer_and_a_failure_there_does_not_stop_storing() {
    let e = env().await;
    let full = crate::api::build_router(e.state.clone());
    e.on("deepseek").await;
    e.list("").await;
    let store = |key: &str| json!({ "provider": "deepseek", "api_key": key });
    call(&full, "POST", "/api/providers/key", ROOT, Some(store("sk-test-other-account-0001"))).await;
    assert!(super::latest(&e.state.db, "deepseek").is_none());
    e.state
        .db
        .with_conn(|c| {
            c.execute_batch("DROP TABLE provider_balances; CREATE VIEW provider_balances AS SELECT 1 AS x;")?;
            Ok(())
        })
        .unwrap();
    let (st, v) = call(&full, "POST", "/api/providers/key", ROOT, Some(store("sk-test-third-account-001"))).await;
    assert_eq!((st, v["ok"].as_bool()), (StatusCode::OK, Some(true)));
    assert_eq!(e.state.vault.stored_key("deepseek").as_deref(), Some("sk-test-third-account-001"));
}

// ---- OpenRouter's two questions ---------------------------------------------------------

#[tokio::test]
async fn a_key_that_may_not_read_the_account_shows_its_own_limit_or_stops() {
    let e = env().await;
    e.on("openrouter").await;
    e.stand_in.answer(CREDITS_PATH, status(403));
    e.stand_in.answer(KEY_PATH, ok(r#"{"data":{"limit":50,"limit_remaining":12.3400}}"#));
    let v = e.refresh("openrouter").await;
    assert_eq!(values(&v), ["12.3400"]);
    assert!(v["note"].as_str().unwrap().contains("may not read"), "{v}");
    e.pass(60);
    e.refresh("openrouter").await;
    assert_eq!((e.stand_in.hits(CREDITS_PATH), e.stand_in.hits(KEY_PATH)), (1, 2), "the account is not asked again");
    // With no limit of its own there is nothing this key may read.
    e.stand_in.answer(KEY_PATH, ok(KEY_OK));
    e.pass(60);
    let v = e.refresh("openrouter").await;
    assert!(state_of(&v).contains("does not let this key read the balance"), "{v}");
    e.pass(86_400);
    e.refresh("openrouter").await;
    assert_eq!(e.stand_in.total(), 4);
}

// ---- the Ollama Cloud key stays Ollama Cloud's -----------------------------------------------

#[tokio::test]
async fn an_ollama_cloud_key_offers_no_model_and_never_reaches_a_local_ollama() {
    let e = env().await;
    let full = crate::api::build_router(e.state.clone());
    let ask = |method: &'static str, uri: &'static str, body: Option<Value>| {
        let full = full.clone();
        async move { call(&full, method, uri, ROOT, body).await.1 }
    };
    // What the picker would choose, and everything it lists to choose from.
    let chosen = |v: &Value| {
        let listed: Vec<String> = v["entries"].as_array().unwrap().iter().map(|e| format!("{}:{}", e["provider"], e["model_id"])).collect();
        (v["choice"]["status"].clone(), v["choice"]["pick"].clone(), listed)
    };
    let pick = json!({ "prompt": "write a parser", "privacy_class": "api_ok" });
    ask("GET", "/api/discovery", None).await; // the picker lists from the last scan
    let before = chosen(&ask("POST", "/api/model-picker", Some(pick.clone())).await);
    let prices = ask("GET", "/api/spend/prices", None).await;

    let body = json!({ "provider": "ollama_cloud", "api_key": OLLAMA_KEY });
    assert_eq!(call(&full, "POST", "/api/providers/key", ROOT, Some(body)).await.0, StatusCode::OK);

    ask("GET", "/api/discovery", None).await; // a new key drops the last scan
    assert_eq!(chosen(&ask("POST", "/api/model-picker", Some(pick)).await), before);
    assert_eq!(ask("GET", "/api/spend/prices", None).await, prices);
    let picker = ask("POST", "/api/model-picker", Some(json!({}))).await.to_string();
    assert!(picker.contains("local_builtin"), "the picker answered: {picker}");
    assert!(!picker.contains("ollama_cloud"), "{picker}");
    for uri in ["/api/discovery", "/api/health"] {
        let v = ask("GET", uri, None).await.to_string();
        assert!(!v.contains("ollama_cloud") && !v.contains(OLLAMA_KEY), "{uri}: {v}");
    }

    e.stand_in.answer("/v1/chat/completions", ok(r#"{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}]}"#));
    e.stand_in.answer("/api/show", ok("{}"));
    let req = crate::providers::GenerationRequest {
        provider: "ollama".into(),
        model_id: "m".into(),
        endpoint: Some(format!("{}/v1", e.stand_in.base)),
        privacy_class: "local_only".into(),
        explanation_level: "Standard".into(),
        messages: vec![crate::providers::ChatMessage { role: "user".into(), content: "hello".into() }],
        temperature: 0.0,
        max_tokens: 16,
        context_limit: 4096,
    };
    let permit = crate::spend::Permit::unmetered_for_test(&req);
    crate::providers::generate_completion(&req, &permit, &e.state.vault, true, 0.0).await.unwrap();
    assert_eq!(e.stand_in.hits("/v1/chat/completions"), 1);
    for (path, sent) in e.stand_in.seen.lock().unwrap().iter() {
        assert!(!sent.contains(OLLAMA_KEY) && !sent.contains("authorization"), "{path}");
    }
}

// ---- reading amounts ---------------------------------------------------------------------------

#[test]
fn amounts_are_read_as_decimal_text() {
    let units = |t: &str| parse::scaled(t).map(parse::plain);
    for (text, plain) in [
        ("0", "0"),
        ("110.00", "110"),
        ("-0.5", "-0.5"),
        ("1e-7", "0.0000001"),
        ("2.5E3", "2500"),
        ("0.30000000000000004", "0.30000000000000004"),
        ("9999999999999.999999999999999999999999", "9999999999999.999999999999999999999999"),
    ] {
        assert_eq!(units(text).as_deref(), Some(plain), "{text}");
    }
    for text in ["", "-", ".5", "5.", "1,5", "NaN", "Infinity", "0x1", " 1", "10000000000000", "1e99", "1e-30", "1.1234567890123456789012345"] {
        assert_eq!(parse::scaled(text), None, "{text}");
    }
    let v = parse::read_json(r#"{"a":-1.50e1,"b":"7 \" 8","c":[0.1,true,null]}"#).unwrap();
    assert_eq!(v["a"], "\u{1}-1.50e1");
    assert_eq!(v["b"], "7 \" 8");
    assert!(parse::read_json("{1:2}").is_none() && parse::read_json("{\"a\":01}").is_none());
}

#[test]
fn what_cannot_be_read_is_unknown_never_zero() {
    let read = |t: &str| parse::read_json(t).unwrap();
    let kinds = |a: Vec<super::Amount>| -> Vec<(String, Option<String>)> { a.into_iter().map(|a| (a.kind, a.value)).collect() };
    let unknown = ("unknown".to_string(), None);
    let exact = |v: &str| ("exact".to_string(), Some(v.to_string()));
    let old = read(r#"{"included":{"session":{"remaining_percent":101},"weekly":{"remaining_percent":40.5}},"purchased":{}}"#);
    assert_eq!(kinds(parse::ollama(&old).unwrap().amounts), [unknown.clone(), exact("40.5"), unknown.clone()]);
    // Used more than bought is a debt, which is a real figure.
    let owed = read(r#"{"data":{"total_credits":1,"total_usage":1.25,"grant_credits":5,"grant_usage":2}}"#);
    assert_eq!(kinds(parse::openrouter_credits(&owed).unwrap()), [exact("-0.25"), exact("3")]);
    for bad in [r#"{"data":{"total_credits":"1","total_usage":0}}"#, r#"{"data":{"total_credits":1}}"#, r#"{"data":{"total_credits":-1,"total_usage":0}}"#] {
        assert_eq!(kinds(parse::openrouter_credits(&read(bad)).unwrap()), [unknown.clone()], "{bad}");
    }
    let twice = read(r#"{"balance_infos":[{"currency":"USD","total_balance":"1"},{"currency":"USD","total_balance":"2"}]}"#);
    assert!(parse::deepseek(&twice).is_none());
    assert!(parse::deepseek(&read(r#"{"balance_infos":[{"currency":"sk-secret","total_balance":"1"}]}"#)).is_none());
}

#[test]
fn the_key_goes_only_to_these_hosts() {
    let hosts: Vec<&str> = super::Provider::ALL.map(super::Provider::host).to_vec();
    assert_eq!(hosts, ["api.deepseek.com", "openrouter.ai", "ollama.com"]);
    for p in super::Provider::ALL {
        assert_eq!(super::fetch::url(p, "/x"), format!("https://{}/x", p.host()));
    }
}

// ---- keys entered by card, and OpenRouter's half answers --------------------

/// Runs itself again without the variable, which would stop the card being made.
#[tokio::test]
async fn a_key_entered_by_card_forgets_the_old_answer_and_refusal() {
    const NAME: &str = "balances::tests::a_key_entered_by_card_forgets_the_old_answer_and_refusal";
    if std::env::var("HARNESS_TEST_BALANCE_CARD").is_err() {
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env("HARNESS_TEST_BALANCE_CARD", "1")
            .env_remove("DEEPSEEK_API_KEY")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let e = env().await;
    let full = crate::api::build_router(e.state.clone());
    e.on("deepseek").await;
    e.list("").await;
    e.pass(60);
    e.stand_in.answer(DEEPSEEK_PATH, status(401));
    assert!(state_of(&e.refresh("deepseek").await).contains("did not accept the key"));
    // The key is gone from the store without any route having been used.
    e.state.vault.set_key("deepseek", String::new());
    let sid = e.state.db.create_session("c", "api_ok", "m", "claude", "Auto", "Standard", "native").unwrap().id;
    let card = json!({ "session_id": sid, "kind": "secret_request", "title": "Key", "summary": "Key", "provider": "deepseek" });
    let (st, card) = call(&full, "POST", "/api/inbox/cards", ROOT, Some(card)).await;
    assert_eq!(st, StatusCode::CREATED, "{card}");
    let body = json!({ "payload_hash": card["payload_hash"], "secret": "sk-test-by-card-0000000001" });
    let uri = format!("/api/inbox/cards/{}/secret", card["id"].as_str().unwrap());
    let (st, v) = call(&full, "POST", &uri, ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert!(super::latest(&e.state.db, "deepseek").is_none());
    e.stand_in.answer(DEEPSEEK_PATH, ok(DEEPSEEK_OK));
    e.pass(60);
    assert_eq!(state_of(&e.refresh("deepseek").await), "Up to date.");
}

#[tokio::test]
async fn a_refusal_to_read_the_account_is_kept_when_the_key_question_fails() {
    for (code, wait) in [(500, None), (429, Some("60"))] {
        let e = env().await;
        e.on("openrouter").await;
        e.stand_in.answer(CREDITS_PATH, status(403));
        let mut r = status(code);
        r.headers.extend(wait.map(|w| ("retry-after", w.to_string())));
        e.stand_in.answer(KEY_PATH, r);
        e.refresh("openrouter").await;
        e.stand_in.answer(KEY_PATH, ok(KEY_OK));
        e.pass(60);
        e.refresh("openrouter").await;
        assert_eq!((e.stand_in.hits(CREDITS_PATH), e.stand_in.hits(KEY_PATH)), (1, 2), "{code}");
    }
}

#[tokio::test]
async fn a_failed_account_question_is_shown_as_unknown_beside_the_limit() {
    let e = env().await;
    e.on("openrouter").await;
    e.stand_in.answer(CREDITS_PATH, status(500));
    e.stand_in.answer(KEY_PATH, ok(r#"{"data":{"limit":50,"limit_remaining":7}}"#));
    let v = e.refresh("openrouter").await;
    assert_eq!(
        amounts(&v)[0],
        ("account credits left".to_string(), "?".to_string(), "USD".to_string())
    );
    assert_eq!(values(&v), ["?", "7"]);
    assert_eq!(v["amounts"][0]["reason"], "OpenRouter answered with error 500.");
}

// ---- clocks, waits and changes during a request ------------------------------

#[tokio::test]
async fn a_clock_set_back_does_not_block_asking() {
    let e = env().await;
    e.on("deepseek").await;
    let mut r = status(429);
    r.headers.push(("retry-after", "3600".into()));
    e.stand_in.answer(DEEPSEEK_PATH, r);
    e.refresh("deepseek").await;
    e.stand_in.answer(DEEPSEEK_PATH, ok(DEEPSEEK_OK));
    // A little back: the limits still hold.
    e.pass(-30);
    e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 1);
    // Far back: a wait that now lies more than a day ahead is dropped.
    e.pass(-200_000);
    let v = e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 2);
    assert_eq!(v["old"], false);
    e.pass(-86_400);
    e.lock(true);
    let v = e.list("").await;
    assert_eq!(of(&v, "deepseek")["old"], true, "an answer from the future is old");
    // With no wait at all, the time of the last attempt alone does not block.
    e.lock(false);
    e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 3);
}

#[tokio::test]
async fn a_chat_made_local_only_just_before_the_send_stops_it() {
    let e = env().await;
    e.on("deepseek").await;
    let sid = e.state.db.create_session("c", "api_ok", "m", "claude", "Auto", "Standard", "native").unwrap().id;
    let mut engine = e.engine.clone();
    let db = e.state.db.clone();
    let id = sid.clone();
    engine.before_send = Some(Arc::new(move || {
        db.with_conn(|c| {
            c.execute("UPDATE sessions SET privacy_class = 'local_only' WHERE id = ?1", [&id])?;
            Ok(())
        })
        .unwrap();
    }));
    let app = app_for(&e.state, engine, owner());
    let (_, v) = call(&app, "POST", &format!("/provider-balances/deepseek/refresh?session={sid}"), ROOT, None).await;
    assert_eq!(state_of(&v), own_words("local_only"));
    assert_eq!(e.stand_in.total(), 0);
}

fn own_words(level: &'static str) -> String {
    super::fetch::words(crate::privacy::Cause::Own { of: crate::privacy::Of::Chat, level })
}

fn locked_words() -> String {
    super::fetch::words(crate::privacy::Cause::Setting { unreadable: false, airplane_too: false, own_too: None })
}

#[tokio::test]
async fn a_request_cut_short_still_counts() {
    let e = env().await;
    e.on("deepseek").await;
    e.stand_in.answer(DEEPSEEK_PATH, Reply { hang: true, ..ok("") });
    let app = e.app.clone();
    let caller = tokio::spawn(async move { call(&app, "POST", "/provider-balances/deepseek/refresh", ROOT, None).await });
    while e.stand_in.total() == 0 {
        tokio::task::yield_now().await;
    }
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    e.stand_in.answer(DEEPSEEK_PATH, ok(DEEPSEEK_OK));
    e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 1);
}

#[tokio::test]
async fn an_answer_for_a_replaced_key_is_not_kept() {
    let e = env().await;
    e.on("deepseek").await;
    let db = e.state.db.clone();
    *e.stand_in.on_hit.lock().unwrap() = Some(Box::new(move || super::key_stored(&db, "deepseek")));
    e.refresh("deepseek").await;
    assert_eq!(e.stand_in.total(), 1);
    assert!(super::latest(&e.state.db, "deepseek").is_none());
}

#[tokio::test]
async fn a_local_only_chat_is_told_of_local_only_under_airplane_mode() {
    let e = env().await;
    e.on("deepseek").await;
    e.state.db.set_setting(crate::privacy::AIRPLANE_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    let sid = e.state.db.create_session("c", "local_only", "m", "deepseek", "Auto", "Simple", "native").unwrap().id;
    let uri = format!("/provider-balances/deepseek/refresh?session={sid}");
    let (_, v) = call(&e.app, "POST", &uri, ROOT, None).await;
    assert_eq!(state_of(&v), own_words("local_only"));
    assert_eq!(e.stand_in.total(), 0);
}

#[tokio::test]
async fn airplane_mode_sends_nothing() {
    let e = env().await;
    e.on("deepseek").await;
    e.state.db.set_setting(crate::privacy::AIRPLANE_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    let v = e.refresh("deepseek").await;
    assert_eq!(state_of(&v), super::fetch::words(crate::privacy::Cause::Airplane { unreadable: false }));
    assert_eq!(v["held"], "airplane");
    assert_eq!(e.stand_in.total(), 0);
    assert!(e.audit().iter().any(|r| r["outcome"] == "denied" && r["reason"] == "Airplane Mode"));
}

#[tokio::test]
async fn long_waits_and_busy_providers_are_waited_for() {
    for (code, wait) in [(429, "99999999999999999999999999"), (503, "86400")] {
        let e = env().await;
        e.on("deepseek").await;
        let mut r = status(code);
        r.headers.push(("retry-after", wait.to_string()));
        e.stand_in.answer(DEEPSEEK_PATH, r);
        let v = e.refresh("deepseek").await;
        assert_eq!(state_of(&v), "DeepSeek asked TOOL to wait before asking again.", "{code}");
        e.pass(86_399);
        e.refresh("deepseek").await;
        assert_eq!(e.stand_in.total(), 1, "{code}");
        e.pass(1);
        e.refresh("deepseek").await;
        assert_eq!(e.stand_in.total(), 2, "{code}");
    }
}

#[tokio::test]
async fn turning_on_what_is_on_changes_nothing() {
    let e = env().await;
    e.on("deepseek").await;
    e.stand_in.answer(DEEPSEEK_PATH, status(401));
    e.refresh("deepseek").await;
    let records = e.audit().len();
    let v = e.turn("deepseek", true).await;
    assert!(state_of(&v).contains("did not accept the key"), "{v}");
    assert_eq!(e.audit().len(), records);
}

#[test]
fn zero_has_no_sign() {
    let v = parse::read_json(r#"{"balance_infos":[{"currency":"USD","total_balance":"-0.00"}]}"#).unwrap();
    assert_eq!(parse::deepseek(&v).unwrap().amounts[0].value.as_deref(), Some("0.00"));
}
#[tokio::test]
async fn a_key_replaced_between_two_questions_gets_neither_the_second_nor_the_refusal() {
    const NEW_KEY: &str = "sk-or-test-router-000000000004";
    let e = env().await;
    e.on("openrouter").await;
    e.stand_in.answer(CREDITS_PATH, status(403));
    let (db, vault) = (e.state.db.clone(), e.state.vault.clone());
    *e.stand_in.on_hit.lock().unwrap() = Some(Box::new(move || {
        vault.set_key("openrouter", NEW_KEY.into());
        super::key_stored(&db, "openrouter");
    }));
    e.refresh("openrouter").await;
    assert_eq!((e.stand_in.hits(CREDITS_PATH), e.stand_in.hits(KEY_PATH)), (1, 0));
    *e.stand_in.on_hit.lock().unwrap() = None;
    e.stand_in.answer(CREDITS_PATH, ok(CREDITS_OK));
    e.pass(60);
    e.refresh("openrouter").await;
    assert_eq!((e.stand_in.hits(CREDITS_PATH), e.stand_in.hits(KEY_PATH)), (2, 1));
    let seen = e.stand_in.seen.lock().unwrap();
    assert!(seen.last().unwrap().1.contains(NEW_KEY));
}