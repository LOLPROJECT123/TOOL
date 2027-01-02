//! Claims on files (#33): the limits, and through the real router (sign-in,
//! agent tokens, helpers, tool calls).

use super::*;
use axum::body::Body;
use axum::http::Request;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootSENTINELfileclaims0123456789abcdef01";
const CLAIMS_AT: &str = "/api/agents/claims";
const RELEASE: &str = "/api/agents/claims/release";
const ALL: &str = "/api/agents/claims/all";
const FREE: &str = "/api/agents/claims/free";

fn holder(session: &str, name: &str) -> Holder {
    Holder { session_id: session.into(), actor: format!("agent:{name}"), name: name.into(), chain: Vec::new() }
}

fn take(r: &mut Registry, db: &Database, who: &Holder, file: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, E> {
    r.claim(db, file.into(), who.clone(), file.into(), DEFAULT_MINUTES, now)
}

#[test]
fn one_holder_and_all_together_are_limited_and_old_claims_make_room() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("h.db")).unwrap();
    let mut r = Registry::default();
    let now = Utc::now();
    let a = holder("s", "a");
    for i in 0..MAX_PER_HOLDER {
        take(&mut r, &db, &a, &format!("f{i}"), now).unwrap();
    }
    assert_eq!(take(&mut r, &db, &a, "more", now).unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
    // Renewing is not one more.
    take(&mut r, &db, &a, "f0", now).unwrap();
    let mut others = 0;
    while r.0.len() < MAX_ALL {
        take(&mut r, &db, &holder("s", &format!("b{}", others / MAX_PER_HOLDER)), &format!("g{others}"), now).unwrap();
        others += 1;
    }
    let late = holder("s", "late");
    assert_eq!(take(&mut r, &db, &late, "more", now).unwrap_err().0, StatusCode::TOO_MANY_REQUESTS);
    let after = now + chrono::Duration::minutes(DEFAULT_MINUTES + 1);
    take(&mut r, &db, &late, "more", after).unwrap();
    assert_eq!(r.0.len(), 1);
}

#[test]
fn of_two_claims_on_one_file_one_wins_and_the_holder_renews() {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("h.db")).unwrap();
    let mut r = Registry::default();
    let now = Utc::now();
    let (a, b) = (holder("s", "a"), holder("s", "b"));
    let first = take(&mut r, &db, &a, "f", now).unwrap();
    assert_eq!(take(&mut r, &db, &b, "f", now).unwrap_err().0, StatusCode::CONFLICT);
    let later = now + chrono::Duration::minutes(5);
    assert!(take(&mut r, &db, &a, "f", later).unwrap() > first);
    // The same name in another chat is another holder.
    assert_eq!(take(&mut r, &db, &holder("t", "a"), "f", later).unwrap_err().0, StatusCode::CONFLICT);
    assert!(!r.release("f", "s", "agent:b", later));
    assert!(r.release("f", "s", "agent:a", later));
    take(&mut r, &db, &b, "f", later).unwrap();
}

struct Env {
    state: AppState,
    app: Router,
    _dir: tempfile::TempDir,
}

fn env() -> Env {
    if !crate::sandbox::active_sandbox_tier().filesystem_confined {
        let mut t = crate::sandbox::fallback_tier_for_test();
        t.filesystem_confined = true;
        t.notes = "test override: labelled sandboxed so agent tokens reach the middleware allowlist".into();
        crate::sandbox::set_tier_override_for_test(Some(t));
    }
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    std::fs::write(data_dir.join("auth-token"), format!("{}\n", ROOT)).unwrap();
    std::fs::create_dir_all(data_dir.join("workspace")).unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data_dir.clone();
    cfg.db_path = data_dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    cfg.port = 7700;
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default())),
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
    };
    let app = crate::api::build_router(state.clone());
    Env { _dir: dir, state, app }
}

async fn call(e: &Env, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder().method(method).uri(uri).header("host", "127.0.0.1:7700").header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = e.app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

struct Agent {
    id: String,
    token: String,
    session: String,
}

fn chat(e: &Env, title: &str) -> String {
    e.state.db.create_session(title, "api_ok", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id
}

async fn agent(e: &Env, session: &str, name: &str) -> Agent {
    let body = json!({ "agent_id": name, "session_id": session, "max_depth": 2, "max_sandbox_mode": "workspace_write",
        "caps": ["agents.team", "agents.delegate", "tools.call"] });
    let (st, v) = call(e, "POST", "/api/principals/agents", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    Agent { id: v["principal"]["id"].as_str().unwrap().into(), token: v["token"].as_str().unwrap().into(), session: session.into() }
}

async fn helper(e: &Env, parent: &Agent) -> Agent {
    let body = json!({ "caps": ["agents.team"] });
    let (st, v) = call(e, "POST", "/api/principals/agents/delegate", &parent.token, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{v}");
    Agent { id: v["principal"]["id"].as_str().unwrap().into(), token: v["token"].as_str().unwrap().into(), session: parent.session.clone() }
}

async fn claim_of(e: &Env, who: &Agent, path: &str) -> (StatusCode, Value) {
    call(e, "POST", CLAIMS_AT, &who.token, Some(json!({ "path": path }))).await
}

/// `who` asks to write a new text over `path` through the tool call route.
async fn write_by(e: &Env, who: &Agent, path: &str) -> Value {
    let body = json!({ "tool": "file_write", "args": { "path": path, "content": "text" }, "session_id": who.session,
        "actor": "x", "source_trust": "agent", "sandbox_mode": "workspace_write", "approval_policy": "granular" });
    let (st, v) = call(e, "POST", "/api/tools/call", &who.token, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

async fn listed(e: &Env, who: &Agent) -> Vec<(String, String, bool)> {
    let (st, v) = call(e, "GET", CLAIMS_AT, &who.token, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let text = |c: &Value, key: &str| c[key].as_str().unwrap().to_string();
    v["claims"].as_array().unwrap().iter().map(|c| (text(c, "path"), text(c, "agent"), c["you"].as_bool().unwrap())).collect()
}

#[tokio::test]
async fn a_claim_holds_other_agents_back_until_it_is_released_or_its_token_ends() {
    let e = env();
    let s = chat(&e, "one");
    let (a, b) = (agent(&e, &s, "a").await, agent(&e, &s, "b").await);
    let (st, v) = claim_of(&e, &a, "a.txt").await;
    assert_eq!((st, &v["path"]), (StatusCode::OK, &json!("a.txt")), "{v}");
    let (st, v) = claim_of(&e, &b, "a.txt").await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    let r = write_by(&e, &b, "a.txt").await;
    assert_eq!((&r["status"], &r["reason"]), (&json!("blocked_file_claimed"), &v["error"]), "{r}");
    assert_eq!(write_by(&e, &a, "a.txt").await["status"], "approval_required");

    let (_, v) = call(&e, "POST", RELEASE, &b.token, Some(json!({ "path": "a.txt" }))).await;
    assert_eq!(v, json!({ "released": false }));
    let (_, v) = call(&e, "POST", RELEASE, &a.token, Some(json!({ "path": "a.txt" }))).await;
    assert_eq!(v, json!({ "released": true }));
    assert_eq!(write_by(&e, &b, "a.txt").await["status"], "approval_required");

    // A revoked token.
    claim_of(&e, &a, "b.txt").await;
    let (st, v) = call(&e, "DELETE", &format!("/api/principals/{}", a.id), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(write_by(&e, &b, "b.txt").await["status"], "approval_required");
    let (st, v) = claim_of(&e, &b, "b.txt").await;
    assert_eq!(st, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn a_helpers_claim_ends_with_its_parent() {
    let e = env();
    let s = chat(&e, "one");
    let (parent, other) = (agent(&e, &s, "parent").await, agent(&e, &s, "other").await);
    let child = helper(&e, &parent).await;
    let (st, v) = claim_of(&e, &child, "a.txt").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(write_by(&e, &other, "a.txt").await["status"], "blocked_file_claimed");
    // Only the parent's own row: its helper's still looks unrevoked.
    e.state.db.with_conn(|c| Ok(c.execute("UPDATE principals SET expires_at = 0 WHERE id = ?1", [&parent.id])?)).unwrap();
    assert_eq!(write_by(&e, &other, "a.txt").await["status"], "approval_required");
}

#[tokio::test]
async fn each_chat_sees_its_own_claims_and_the_owner_sees_and_frees_all() {
    let e = env();
    let (one, two) = (chat(&e, "one"), chat(&e, "two"));
    let (a, b) = (agent(&e, &one, "a").await, agent(&e, &one, "b").await);
    let c = agent(&e, &two, "c").await;
    claim_of(&e, &a, "a.txt").await;
    claim_of(&e, &c, "c.txt").await;
    assert_eq!(listed(&e, &b).await, [("a.txt".to_string(), "a".to_string(), false)]);
    assert_eq!(listed(&e, &c).await, [("c.txt".to_string(), "c".to_string(), true)]);
    let (_, v) = claim_of(&e, &c, "a.txt").await;
    assert!(v["error"].as_str().unwrap().starts_with("a.txt is claimed by another agent until "), "{v}");

    for (method, uri) in [("GET", ALL), ("POST", FREE)] {
        let (st, _) = call(&e, method, uri, &a.token, Some(json!({ "id": "x" }))).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{uri}");
    }
    let (_, v) = call(&e, "POST", CLAIMS_AT, ROOT, Some(json!({ "path": "a.txt" }))).await;
    assert_eq!(v["error"], team::NOT_PERMITTED);

    let (st, v) = call(&e, "GET", ALL, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    // Other tests of this run hold claims too; only these chats' are counted.
    let all: Vec<&Value> =
        v["claims"].as_array().unwrap().iter().filter(|c| c["session_id"] == one.as_str() || c["session_id"] == two.as_str()).collect();
    assert_eq!(all.len(), 2, "{v}");
    assert_eq!((&all[0]["path"], &all[0]["agent"], &all[0]["chat"]), (&json!("a.txt"), &json!("a"), &json!("one")));
    let id = all[0]["id"].as_str().unwrap().to_string();
    let (_, v) = call(&e, "POST", FREE, ROOT, Some(json!({ "id": id }))).await;
    assert_eq!(v, json!({ "released": true }));
    let (_, v) = call(&e, "POST", FREE, ROOT, Some(json!({ "id": id }))).await;
    assert_eq!(v, json!({ "released": false }));
    assert_eq!(write_by(&e, &b, "a.txt").await["status"], "approval_required");
    let audit = serde_json::to_string(&e.state.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains("claim path=a.txt until=") && audit.contains("freed path=a.txt holder=agent:a"), "{audit}");
}

/// The owner's two routes ask for the owner themselves, without the sign-in
/// layer in front of them.
#[tokio::test]
async fn the_owners_routes_refuse_an_agent_by_themselves() {
    use crate::principal::{AgentPrincipal, Cap};
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "a").await;
    claim_of(&e, &a, "a.txt").await;
    let (_, v) = call(&e, "GET", ALL, ROOT, None).await;
    let id = v["claims"].as_array().unwrap().iter().find(|c| c["session_id"] == s.as_str()).unwrap()["id"].clone();

    let bare: Router = Router::new().nest("/api", routes()).with_state(e.state.clone());
    for (method, uri) in [("GET", ALL), ("POST", FREE)] {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "id": id }).to_string()))
            .unwrap();
        req.extensions_mut().insert(Principal::Agent(AgentPrincipal {
            id: a.id.clone(),
            agent_id: "a".into(),
            session_id: s.clone(),
            caps: vec![Cap::Team],
            max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
            expires_at: i64::MAX,
            lineage: Default::default(),
        }));
        assert_eq!(bare.clone().oneshot(req).await.unwrap().status(), StatusCode::FORBIDDEN, "{uri}");
    }
    assert_eq!(listed(&e, &a).await.len(), 1);
}

#[tokio::test]
async fn what_is_asked_for_is_checked() {
    let e = env();
    let s = chat(&e, "one");
    let a = agent(&e, &s, "a").await;
    for body in [
        json!({ "path": "a.txt", "minutes": 0 }),
        json!({ "path": "a.txt", "minutes": 31 }),
        json!({ "path": "a.txt", "holder": "b" }),
        json!({ "path": "../outside.txt" }),
        json!({ "path": ".git/config" }),
    ] {
        let (st, v) = call(&e, "POST", CLAIMS_AT, &a.token, Some(body.clone())).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{body} {v}");
        assert!(!v["error"].as_str().unwrap().contains("outside.txt"), "{v}");
    }
    assert!(listed(&e, &a).await.is_empty());
    let (st, v) = call(&e, "POST", CLAIMS_AT, &a.token, Some(json!({ "path": "a.txt", "minutes": 30 }))).await;
    assert_eq!(st, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn the_mcp_tools_are_the_same_claims() {
    let e = env();
    let s = chat(&e, "one");
    let (a, b) = (agent(&e, &s, "a").await, agent(&e, &s, "b").await);
    let tool = |name: &str, arguments: Value| {
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": name, "arguments": arguments } })
    };
    let (_, v) = call(&e, "POST", "/api/agents/mcp", &a.token, Some(tool("claim_file", json!({ "path": "a.txt" })))).await;
    assert_eq!(v["result"]["structuredContent"]["path"], "a.txt", "{v}");
    let (_, refused) = claim_of(&e, &b, "a.txt").await;
    let (_, v) = call(&e, "POST", "/api/agents/mcp", &b.token, Some(tool("claim_file", json!({ "path": "a.txt" })))).await;
    assert_eq!((&v["result"]["isError"], &v["result"]["content"][0]["text"]), (&json!(true), &refused["error"]));
    let (_, v) = call(&e, "POST", "/api/agents/mcp", &b.token, Some(tool("list_claims", json!({})))).await;
    let (_, plain) = call(&e, "GET", CLAIMS_AT, &b.token, None).await;
    assert_eq!(v["result"]["structuredContent"], plain);
    let (_, v) = call(&e, "POST", "/api/agents/mcp", &a.token, Some(tool("release_file", json!({ "path": "a.txt" })))).await;
    assert_eq!(v["result"]["structuredContent"], json!({ "released": true }), "{v}");
    assert!(listed(&e, &b).await.is_empty());
}
