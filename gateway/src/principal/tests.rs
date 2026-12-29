//! Server-derived identity tests, through the real router (`build_router`,
//! including the auth middleware). Each guard has a test that fails if the
//! guard is removed; the PR description lists the mutation run for each.

use super::*;
use axum::body::Body;
use axum::http::Request;
use std::path::PathBuf;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootSENTINELdatadirtoken0123456789abcdef";

struct Env {
    data_dir: PathBuf,
    db: Database,
    app: Router,
    _dir: tempfile::TempDir,
}

/// Agents are refused outright on hosts without an OS sandbox. So that the
/// identity guards are still tested on such hosts (e.g. Linux CI without
/// bwrap), the router tests label this thread as sandboxed. They only run
/// in-gateway file tools, which never use the OS sandbox. The real-sandbox
/// test checks the host tier before calling `env()`.
fn assume_sandboxed_host() {
    if !crate::sandbox::active_sandbox_tier().filesystem_confined {
        let mut t = crate::sandbox::fallback_tier_for_test();
        t.filesystem_confined = true;
        t.notes = "test override: labelled sandboxed for in-gateway file tools".into();
        crate::sandbox::set_tier_override_for_test(Some(t));
    }
}

fn env() -> Env {
    assume_sandboxed_host();
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data_dir.clone();
    cfg.db_path = data_dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    std::fs::write(data_dir.join("auth-token"), format!("{}\n", ROOT)).unwrap();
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
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    let db = state.db.clone();
    Env { _dir: dir, data_dir, db, app: crate::api::build_router(state) }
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

/// `POST /api/auth/pair` with a given peer address (`None`: no ConnectInfo,
/// as from a server built without `into_make_service_with_connect_info`).
async fn pair_from(app: &Router, code: &str, peer: Option<std::net::SocketAddr>) -> (StatusCode, String) {
    let mut req = Request::post("/api/auth/pair")
        .header("host", "127.0.0.1:7700")
        .header("content-type", "application/json")
        .body(Body::from(json!({ "code": code }).to_string()))
        .unwrap();
    if let Some(p) = peer {
        req.extensions_mut().insert(axum::extract::ConnectInfo(p));
    }
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

fn loopback() -> Option<std::net::SocketAddr> {
    Some(std::net::SocketAddr::from(([127, 0, 0, 1], 50_000)))
}

async fn pair(app: &Router, code: &str) -> (StatusCode, String) {
    pair_from(app, code, loopback()).await
}

/// Issue an agent token through the owner route.
async fn agent(e: &Env, session: &str, caps: &[&str], max_mode: &str) -> (String, String) {
    agent_named(e, "coder", session, caps, max_mode).await
}

async fn agent_named(e: &Env, agent_id: &str, session: &str, caps: &[&str], max_mode: &str) -> (String, String) {
    let (st, body) = call(
        &e.app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({ "agent_id": agent_id, "session_id": session, "caps": caps, "max_sandbox_mode": max_mode })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let v = j(&body);
    (v["token"].as_str().unwrap().to_string(), v["principal"]["id"].as_str().unwrap().to_string())
}

const ALL_CAPS: &[&str] = &["tools.call", "sandbox.exec", "inbox.cards"];

fn write_req(session: &str, file: &str) -> Value {
    json!({
        "session_id": session,
        "actor": "owner",
        "tool_name": "file_write",
        "command": format!("{} hello", file),
        "source_trust": "user",
        "sandbox_mode": "workspace_write",
        "approval_policy": "granular",
    })
}

fn pending_code(db: &Database, approval_id: &str) -> String {
    db.list_approvals()
        .unwrap()
        .into_iter()
        .find(|a| a["id"] == approval_id)
        .unwrap()["code"]
        .as_str()
        .unwrap()
        .to_string()
}

/// Agent asks; returns the approval id. The response never carries the code.
async fn agent_request_approval(e: &Env, tok: &str, body: Value) -> String {
    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(tok), Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    let v = j(&resp);
    assert_eq!(v["status"], "approval_required", "{resp}");
    let id = v["approval"]["id"].as_str().unwrap().to_string();
    let code = pending_code(&e.db, &id);
    assert!(!resp.contains(&code), "approval code leaked to the agent: {resp}");
    id
}

async fn owner_approve(e: &Env, approval_id: &str, extra: Value) {
    let code = pending_code(&e.db, approval_id);
    let mut body = json!({ "decision": "approved" });
    if let (Some(o), Some(x)) = (body.as_object_mut(), extra.as_object()) {
        o.extend(x.clone());
    }
    let (st, resp) = call(&e.app, "POST", &format!("/api/approvals/{}/decide", code), Some(ROOT), Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
}

// ---------------------------------------------------------------------------

/// Guard: deny-by-default allowlist. Every owner-only or unlisted route is
/// 403 for an agent holding every capability; the allowlisted health works.
#[tokio::test]
async fn agent_is_denied_owner_and_unlisted_routes() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "container").await;
    let denied: &[(&str, &str)] = &[
        ("GET", "/api/approvals"),
        ("POST", "/api/approvals/ABCDEF123456/decide"),
        ("GET", "/api/messaging/channels"),
        ("POST", "/api/messaging/inbound"),
        ("GET", "/api/inbox"),
        ("POST", "/api/inbox/cards/x/secret"),
        ("POST", "/api/inbox/cards/x/answer"),
        ("POST", "/api/inbox/cards/x/decide"),
        ("GET", "/api/principals"),
        ("POST", "/api/principals/agents"),
        ("DELETE", "/api/principals/x"),
        ("PUT", "/api/settings/local-only"),
        ("PUT", "/api/settings/profile"),
        ("POST", "/api/providers/key"),
        ("POST", "/api/providers/saved-keys/check"),
        ("GET", "/api/audit"),
        ("GET", "/api/sessions"),
        ("POST", "/api/tools/search"),
        ("POST", "/api/tools/code-mode"),
        ("POST", "/api/tools/hashline/apply"),
        ("POST", "/api/tools/diagnostics"),
        ("POST", "/api/worktrees"),
        ("POST", "/api/memory/store"),
        ("GET", "/v1/models"),
        ("POST", "/v1/chat/completions"),
        ("POST", "/api/health"),
        ("GET", "/api/tools/call"),
    ];
    for (m, uri) in denied {
        let (st, body) = call(&e.app, m, uri, Some(&tok), Some(json!({}))).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}: {body}");
    }
    // Near-miss paths match no API route: 403 from the middleware, or 404
    // from the static-file fallback when web/dist exists. Never a handler.
    for uri in ["/api/health/", "/API/health", "/api//health"] {
        let (st, body) = call(&e.app, "GET", uri, Some(&tok), None).await;
        assert!(!st.is_success(), "{uri}: {st} {body}");
    }
    let (st, _) = call(&e.app, "GET", "/api/health", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    // The owner still reaches an owner route.
    let (st, _) = call(&e.app, "GET", "/api/approvals", Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK);
}

/// Guard: capabilities. An agent without `sandbox.exec` cannot exec.
#[tokio::test]
async fn agent_needs_the_capability_for_each_route() {
    let e = env();
    let (tok, _) = agent(&e, "s1", &["tools.call"], "workspace_write").await;
    let (st, body) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(write_req("s1", "a.txt"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    let (st, body) = call(
        &e.app,
        "POST",
        "/api/inbox/cards",
        Some(&tok),
        Some(json!({"session_id": "s1", "kind": "question", "title": "t", "summary": "s"})),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
}

/// Guard: `OwnerOnly` extractor (defense in depth behind the middleware).
#[tokio::test]
async fn owner_only_extractor_rejects_agents() {
    async fn h(_o: OwnerOnly) -> &'static str {
        "ok"
    }
    let a = Principal::Agent(AgentPrincipal {
        id: "p".into(),
        agent_id: "a".into(),
        session_id: "s".into(),
        caps: vec![],
        max_sandbox_mode: SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    for (p, want) in [
        (Some(a), StatusCode::FORBIDDEN),
        (None, StatusCode::UNAUTHORIZED),
        (Some(Principal::Owner(OwnerPrincipal { session_id: None })), StatusCode::OK),
    ] {
        let mut req = Request::get("/").body(Body::empty()).unwrap();
        if let Some(p) = p {
            req.extensions_mut().insert(p);
        }
        let app: Router = Router::new().route("/", get(h));
        assert_eq!(app.oneshot(req).await.unwrap().status(), want);
    }
}

/// Guard: body session must match the token (exec, tool call, inbox card).
#[tokio::test]
async fn cross_session_requests_are_403() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let (st, body) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(write_req("s2", "a.txt"))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    let tc = json!({"tool": "read", "args": {"path": "a.txt"}, "session_id": "s2", "actor": "a",
        "source_trust": "agent", "sandbox_mode": "read_only", "approval_policy": "granular"});
    let (st, body) = call(&e.app, "POST", "/api/tools/call", Some(&tok), Some(tc)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    let card = json!({"session_id": "s2", "kind": "question", "title": "t", "summary": "s"});
    let (st, body) = call(&e.app, "POST", "/api/inbox/cards", Some(&tok), Some(card)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    // Same session works, and a missing session is filled from the token.
    let card = json!({"kind": "question", "title": "t", "summary": "s"});
    let (st, body) = call(&e.app, "POST", "/api/inbox/cards", Some(&tok), Some(card)).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    assert_eq!(j(&body)["session_id"], "s1");
}

/// Guard: agents never submit approval codes, even the right one; the
/// approval stays pending and the attempt does not count toward lockout.
#[tokio::test]
async fn agent_cannot_submit_an_approval_code() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let id = agent_request_approval(&e, &tok, write_req("s1", "a.txt")).await;
    let code = pending_code(&e.db, &id);
    let mut body = write_req("s1", "a.txt");
    body["approval_code"] = json!(code);
    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(body)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{resp}");
    assert!(!resp.contains(&code));
    let tc = json!({"tool": "write", "args": {"path": "a.txt", "content": "x"}, "session_id": "s1", "actor": "a",
        "source_trust": "agent", "sandbox_mode": "workspace_write", "approval_policy": "granular", "approval_code": code});
    let (st, _) = call(&e.app, "POST", "/api/tools/call", Some(&tok), Some(tc)).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(e.db.list_approvals().unwrap()[0]["status"], "pending");
    assert!(!e.data_dir.join("workspace").join("a.txt").exists());
}

/// Guard: no agent-reachable response contains an approval code (exec,
/// tool call, retry with id, inbox card), and the code-free id flow is the
/// only way an agent's approved action runs.
#[tokio::test]
async fn agent_responses_never_contain_codes() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let id1 = agent_request_approval(&e, &tok, write_req("s1", "a.txt")).await;
    let tc = json!({"tool": "write", "args": {"path": "b.txt", "content": "x"}, "session_id": "s1", "actor": "a",
        "source_trust": "agent", "sandbox_mode": "workspace_write", "approval_policy": "granular"});
    let (st, resp) = call(&e.app, "POST", "/api/tools/call", Some(&tok), Some(tc.clone())).await;
    assert_eq!(st, StatusCode::OK);
    let id2 = j(&resp)["approval"]["id"].as_str().unwrap().to_string();
    let mut retry = tc.clone();
    retry["approval_id"] = json!(id2);
    let (_, retry_resp) = call(&e.app, "POST", "/api/tools/call", Some(&tok), Some(retry)).await;
    let (_, card) = call(
        &e.app,
        "POST",
        "/api/inbox/cards",
        Some(&tok),
        Some(json!({"session_id": "s1", "kind": "question", "title": "t", "summary": "s"})),
    )
    .await;
    let codes: Vec<String> = e.db.list_approvals().unwrap().iter().map(|a| a["code"].as_str().unwrap().to_string()).collect();
    assert_eq!(codes.len(), 2);
    let _ = id1;
    for text in [&resp, &retry_resp, &card] {
        for c in &codes {
            assert!(!text.contains(c.as_str()), "code {c} in agent response {text}");
        }
    }
}

/// Guard: actor, approver and source_trust are server-derived; sandbox mode
/// is clamped to the token's ceiling.
#[tokio::test]
async fn spoofed_identity_fields_are_replaced() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "read_only").await;
    let mut body = write_req("s1", "a.txt");
    body["actor"] = json!("owner");
    body["approver"] = json!("owner");
    body["source_trust"] = json!("user");
    body["sandbox_mode"] = json!("container");
    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    // Clamped to read_only: a write is blocked outright, not even approvable.
    assert_eq!(j(&resp)["status"], "blocked_policy", "{resp}");
    let row = &e.db.list_audit_log().unwrap()[0];
    assert_eq!(row["actor"], "agent:coder");
    assert_eq!(row["sandbox_mode"], "ReadOnly");
    assert!(row["approver"].is_null(), "{row}");

    // source_trust: never "user"; an agent may still mark input untrusted.
    let a = AgentPrincipal {
        id: "p".into(),
        agent_id: "coder".into(),
        session_id: "s1".into(),
        caps: vec![],
        max_sandbox_mode: SandboxMode::WorkspaceWrite,
        expires_at: i64::MAX,
        lineage: Default::default(),
    };
    for (given, want) in [("user", "agent"), ("agent", "agent"), ("owner", "agent"), ("untrusted_web", "untrusted_web"), ("untrusted_tool", "untrusted_tool")] {
        let b = json!({"session_id": "s1", "actor": "owner", "approver": "owner", "source_trust": given, "sandbox_mode": "container", "approval_policy": "granular"});
        let out: Value = serde_json::from_slice(&confine_agent_body(&a, BodyRule::Exec, b.to_string().as_bytes()).unwrap()).unwrap();
        assert_eq!(out["source_trust"], want, "{given}");
        assert_eq!(out["actor"], "agent:coder");
        assert!(out.get("approver").is_none());
        assert_eq!(out["sandbox_mode"], "workspace_write");
    }
    // Through the router: untrusted_web is kept, so the sandbox blocks it.
    let (tok2, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let mut body = write_req("s1", "a.txt");
    body["source_trust"] = json!("untrusted_web");
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok2), Some(body)).await;
    assert_eq!(j(&resp)["status"], "blocked_prompt_injection", "{resp}");
    // Duplicate keys cannot smuggle a second value past the rewrite.
    let dup = br#"{"session_id":"s1","session_id":"s2"}"#;
    assert!(confine_agent_body(&a, BodyRule::Exec, dup).is_err());
}

/// Guard: the owner's `decided_by` / `approver` in a body are ignored.
#[tokio::test]
async fn owner_decided_by_and_approver_are_server_derived() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let id = agent_request_approval(&e, &tok, write_req("s1", "a.txt")).await;
    owner_approve(&e, &id, json!({ "decided_by": "mallory" })).await;
    let a = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id.as_str()).unwrap();
    assert_eq!(a["decided_by"], "owner");

    // Owner exec with a code: the audit approver is the owner label.
    let mut body = write_req("s9", "o.txt");
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(ROOT), Some(body.clone())).await;
    let oid = j(&resp)["approval"]["id"].as_str().unwrap().to_string();
    body["approval_code"] = json!(pending_code(&e.db, &oid));
    body["approver"] = json!("mallory");
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(ROOT), Some(body)).await;
    assert_eq!(j(&resp)["status"], "executed", "{resp}");
    let row = &e.db.list_audit_log().unwrap()[0];
    assert_eq!(row["approver"], "owner", "{row}");
}

/// Guard: owner approves, the agent runs it once by id; pending, used,
/// cross-session and expired ids do nothing.
#[tokio::test]
async fn approval_by_id_runs_once() {
    let e = env();
    let ws = e.data_dir.join("workspace");
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let id = agent_request_approval(&e, &tok, write_req("s1", "a.txt")).await;
    let mut retry = write_req("s1", "a.txt");
    retry["approval_id"] = json!(id);

    // Not approved yet.
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(retry.clone())).await;
    assert_eq!(j(&resp)["status"], "approval_required");
    assert!(j(&resp)["reason"].as_str().unwrap().contains("not approved it yet"), "{resp}");
    assert!(!ws.join("a.txt").exists());

    owner_approve(&e, &id, json!({})).await;

    // Another session's agent cannot use it.
    let (tok_b, _) = agent(&e, "s2", ALL_CAPS, "workspace_write").await;
    let mut other = write_req("s2", "a.txt");
    other["approval_id"] = json!(id);
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok_b), Some(other)).await;
    assert!(j(&resp)["reason"].as_str().unwrap().contains("different session"), "{resp}");
    // A different action in the same session cannot use it either.
    let mut other = write_req("s1", "b.txt");
    other["approval_id"] = json!(id);
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(other)).await;
    assert!(j(&resp)["reason"].as_str().unwrap().contains("different session or a different action"), "{resp}");
    assert!(!ws.join("b.txt").exists());

    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(retry.clone())).await;
    assert_eq!(j(&resp)["status"], "executed", "{resp}");
    assert!(ws.join("a.txt").exists());
    let row = &e.db.list_audit_log().unwrap()[0];
    assert_eq!(row["approver"], "owner");
    assert_eq!(row["approval_id"], id.as_str());

    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(retry)).await;
    assert_eq!(j(&resp)["status"], "approval_required");
    assert!(j(&resp)["reason"].as_str().unwrap().contains("already used"), "{resp}");

    // Expired after approval: refused.
    let id2 = agent_request_approval(&e, &tok, write_req("s1", "c.txt")).await;
    owner_approve(&e, &id2, json!({})).await;
    e.db.with_conn(|c| {
        c.execute("UPDATE approvals SET expires_at = '2000-01-01T00:00:00+00:00' WHERE id = ?1", params![id2])?;
        Ok(())
    })
    .unwrap();
    let mut r2 = write_req("s1", "c.txt");
    r2["approval_id"] = json!(id2);
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(r2)).await;
    assert!(j(&resp)["reason"].as_str().unwrap().contains("expired"), "{resp}");
    assert!(!ws.join("c.txt").exists());
}

/// Guard: single consumption under concurrency. (Interleaved tasks on one
/// runtime thread, so the thread-local tier label applies; consumption takes
/// the DB lock either way.)
#[tokio::test]
async fn approval_by_id_is_consumed_once_under_concurrency() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let id = agent_request_approval(&e, &tok, write_req("s1", "race.txt")).await;
    owner_approve(&e, &id, json!({})).await;
    let mut retry = write_req("s1", "race.txt");
    retry["approval_id"] = json!(id);
    let mut tasks = Vec::new();
    for _ in 0..8 {
        let app = e.app.clone();
        let tok = tok.clone();
        let body = retry.clone();
        tasks.push(tokio::spawn(async move { call(&app, "POST", "/api/sandbox/exec", Some(&tok), Some(body)).await }));
    }
    let mut executed = 0;
    for t in tasks {
        let (_, resp) = t.await.unwrap();
        let v = j(&resp);
        if v["status"] == "executed" {
            executed += 1;
        } else {
            assert!(v["reason"].as_str().unwrap_or("").contains("already used"), "{resp}");
        }
    }
    assert_eq!(executed, 1);
}

/// Guard: revoked and expired tokens are 401 (agents and owner sessions).
#[tokio::test]
async fn revoked_and_expired_tokens_are_401() {
    let e = env();
    let (tok, pid) = agent(&e, "s1", ALL_CAPS, "read_only").await;
    assert_eq!(call(&e.app, "GET", "/api/health", Some(&tok), None).await.0, StatusCode::OK);
    let (st, _) = call(&e.app, "DELETE", &format!("/api/principals/{}", pid), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(call(&e.app, "GET", "/api/health", Some(&tok), None).await.0, StatusCode::UNAUTHORIZED);

    let (tok2, pid2) = agent(&e, "s1", ALL_CAPS, "read_only").await;
    e.db.with_conn(|c| {
        c.execute("UPDATE principals SET expires_at = ?1 WHERE id = ?2", params![now_unix() - 1, pid2])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(call(&e.app, "GET", "/api/health", Some(&tok2), None).await.0, StatusCode::UNAUTHORIZED);

    let (_, owner_tok, _) = issue_owner_session(&e.db).unwrap();
    let (st, list) = call(&e.app, "GET", "/api/principals", Some(&owner_tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!list.contains(&owner_tok) && !list.contains(&sha256_hex(&owner_tok)), "{list}");
    let oid = j(&list).as_array().unwrap().iter().find(|p| p["kind"] == "owner_session").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(call(&e.app, "DELETE", &format!("/api/principals/{}", oid), Some(ROOT), None).await.0, StatusCode::OK);
    assert_eq!(call(&e.app, "GET", "/api/approvals", Some(&owner_tok), None).await.0, StatusCode::UNAUTHORIZED);
    // Garbage and empty tokens.
    assert_eq!(call(&e.app, "GET", "/api/health", Some("hpa_nope"), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&e.app, "GET", "/api/health", None, None).await.0, StatusCode::UNAUTHORIZED);
}

/// Guard: only token hashes are stored.
#[tokio::test]
async fn database_never_holds_raw_tokens_or_pairing_codes() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "read_only").await;
    let (code, _) = mint_pairing_code(&e.db).unwrap();
    let (_, paired) = pair(&e.app, &code).await;
    let owner_tok = j(&paired)["token"].as_str().unwrap().to_string();
    let unused = mint_pairing_code(&e.db).unwrap().0;
    let mut all = Vec::new();
    for entry in std::fs::read_dir(&e.data_dir).unwrap() {
        let p = entry.unwrap().path();
        if p.file_name().unwrap().to_string_lossy().starts_with("harness.db") {
            all.extend(std::fs::read(&p).unwrap());
        }
    }
    let hay = String::from_utf8_lossy(&all);
    for secret in [&tok, &owner_tok, &code, &unused] {
        assert!(!hay.contains(secret.as_str()), "raw secret stored in the database");
    }
    assert!(hay.contains(&sha256_hex(&tok)), "hash should be stored (sanity check that the scan sees rows)");
}

/// Guard: pairing codes work once and expire; bootstrap hands out nothing.
#[tokio::test]
async fn pairing_is_single_use_and_expires() {
    let e = env();
    let (code, _) = mint_pairing_code(&e.db).unwrap();
    let (st, body) = pair(&e.app, &code).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let owner_tok = j(&body)["token"].as_str().unwrap().to_string();
    assert_ne!(owner_tok, ROOT);
    let (st, _) = call(&e.app, "GET", "/api/approvals", Some(&owner_tok), None).await;
    assert_eq!(st, StatusCode::OK, "paired session is an owner");

    let (st, _) = pair(&e.app, &code).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "reuse");

    let (code2, _) = mint_pairing_code(&e.db).unwrap();
    e.db.with_conn(|c| {
        c.execute("UPDATE pairing_codes SET expires_at = ?1 WHERE code_sha256 = ?2", params![now_unix() - 1, sha256_hex(&code2)])?;
        Ok(())
    })
    .unwrap();
    let (st, _) = pair(&e.app, &code2).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "expired");
    let (st, _) = pair(&e.app, "").await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    let (st, body) = call(&e.app, "GET", "/api/auth/bootstrap", None, None).await;
    assert_eq!(st, StatusCode::GONE);
    assert!(!body.contains(ROOT));
    let mut req = Request::get("/api/auth/bootstrap").header("x-harness-bootstrap", "1").body(Body::empty()).unwrap();
    req.extensions_mut().insert(axum::extract::ConnectInfo(std::net::SocketAddr::from(([127, 0, 0, 1], 5555))));
    let res = e.app.clone().oneshot(req).await.unwrap();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains(ROOT));
}

/// A sandboxed command an agent runs (after owner approval) cannot read the
/// root token in the data dir. The workspace is `<data_dir>/workspace`, as in
/// the gateway. The argument path checks are side-stepped on purpose (the
/// parent dir is reached by the shell, not named in an argument), so only the
/// OS sandbox stands in the way. A control run of the same command outside
/// the sandbox proves it would read the token.
#[tokio::test]
async fn real_sandbox_cannot_read_data_dir_token() {
    let tier = crate::sandbox::active_sandbox_tier();
    if !crate::sandbox::real_sandbox_or_skip("real_sandbox_cannot_read_data_dir_token") {
        return;
    }
    let e = env();
    crate::sandbox::register_protected_dir(&e.data_dir);
    let ws = e.data_dir.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    // A link inside the workspace points at the data dir; the command names
    // only the link-free pattern, so the argument checks have nothing to
    // catch and the OS sandbox alone must refuse to read through the link.
    // In-sandbox positive control: the same search does find a workspace file.
    std::fs::write(ws.join("auth-token"), "rootSENTINELinsideWorkspace\n").unwrap();
    let link = ws.join("link");
    #[cfg(windows)]
    {
        let st = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&link)
            .arg(&e.data_dir)
            .output()
            .unwrap();
        assert!(st.status.success(), "could not create the junction");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(&e.data_dir, &link).unwrap();
    #[cfg(windows)]
    let (cmd, control): (&str, Vec<&str>) = ("findstr -s rootSENTINEL auth-token", vec!["findstr", "-s", "rootSENTINEL", "auth-token"]);
    // BSD grep (macOS) follows symbolic links under -R only with -S.
    #[cfg(all(unix, not(target_os = "macos")))]
    let (cmd, control): (&str, Vec<&str>) = ("grep -R rootSENTINEL .", vec!["grep", "-R", "rootSENTINEL", "."]);
    #[cfg(target_os = "macos")]
    let (cmd, control): (&str, Vec<&str>) = ("grep -R -S rootSENTINEL .", vec!["grep", "-R", "-S", "rootSENTINEL", "."]);

    let out = std::process::Command::new(control[0]).args(&control[1..]).current_dir(&ws).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains(ROOT), "control run (no sandbox) should read the token");

    let (tok, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let body = json!({"session_id": "s1", "actor": "a", "tool_name": "shell_exec", "command": cmd,
        "source_trust": "agent", "sandbox_mode": "workspace_write", "approval_policy": "granular"});
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(body.clone())).await;
    let v = j(&resp);
    let resp = if v["status"] == "approval_required" {
        let id = v["approval"]["id"].as_str().unwrap().to_string();
        owner_approve(&e, &id, json!({})).await;
        let mut retry = body.clone();
        retry["approval_id"] = json!(id);
        call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(retry)).await.1
    } else {
        resp
    };
    let v = j(&resp);
    eprintln!("sandboxed run: tier={:?} exit={} stdout={:?} stderr={:?}", tier.tier, v["exit_code"], v["stdout"], v["stderr"]);
    assert_eq!(v["status"], "executed", "the command must reach the OS sandbox: {resp}");
    // Remove the link itself (never its target) before the temp dir is dropped.
    #[cfg(windows)]
    let _ = std::fs::remove_dir(&link);
    #[cfg(unix)]
    let _ = std::fs::remove_file(&link);
    assert!(!resp.contains(ROOT), "sandboxed command read the data-dir token: {resp}");
    assert!(
        v["stdout"].as_str().unwrap_or("").contains("rootSENTINELinsideWorkspace"),
        "the search must have run inside the sandbox: {resp}"
    );
    assert!(e.data_dir.join("auth-token").exists());
}

#[test]
fn seatbelt_profile_denies_protected_dirs() {
    let d = tempfile::tempdir().unwrap();
    crate::sandbox::register_protected_dir(d.path());
    let canon = std::fs::canonicalize(d.path()).unwrap().to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    assert!(crate::sandbox::seatbelt_protected_rules().unwrap().contains(&format!("(deny file-read-data file-write* (subpath \"{}\"))", canon)));
}

// ---------------------------------------------------------------------------
// Review fixes: enum-shape bypass, fallback tier, option paths, caps, floods
// ---------------------------------------------------------------------------

fn test_agent(caps: Vec<Cap>, max: SandboxMode) -> AgentPrincipal {
    AgentPrincipal { id: "p".into(), agent_id: "coder".into(), session_id: "s1".into(), caps, max_sandbox_mode: max, expires_at: i64::MAX, lineage: Default::default() }
}

/// Guard: serde also accepts externally tagged enums ({"container": null}),
/// so enum fields must be plain strings or the request is refused; the
/// effective mode is always written back as a string.
#[tokio::test]
async fn non_string_enum_fields_are_refused_for_agents() {
    let a = test_agent(vec![Cap::ToolsCall, Cap::SandboxExec], SandboxMode::ReadOnly);
    let bad_modes = [json!({"container": null}), json!({"workspace_write": null}), json!(["container"]), json!(null), json!(2), json!("CONTAINER"), json!("root")];
    for m in &bad_modes {
        let b = json!({"session_id": "s1", "sandbox_mode": m, "approval_policy": "granular"});
        assert!(confine_agent_body(&a, BodyRule::Exec, b.to_string().as_bytes()).is_err(), "sandbox_mode {m}");
    }
    let b = json!({"session_id": "s1", "approval_policy": "granular"});
    assert!(confine_agent_body(&a, BodyRule::Exec, b.to_string().as_bytes()).is_err(), "missing sandbox_mode");
    for p in [json!({"on_request": null}), json!(["granular"]), json!(null), json!(true)] {
        let b = json!({"session_id": "s1", "sandbox_mode": "read_only", "approval_policy": p});
        assert!(confine_agent_body(&a, BodyRule::Exec, b.to_string().as_bytes()).is_err(), "approval_policy {p}");
    }
    for id in [json!({"x": 1}), json!(["a"]), json!(5)] {
        let b = json!({"session_id": "s1", "sandbox_mode": "read_only", "approval_policy": "granular", "approval_id": id});
        assert!(confine_agent_body(&a, BodyRule::Exec, b.to_string().as_bytes()).is_err(), "approval_id {id}");
    }
    for t in [json!({"user": null}), json!(["user"]), json!(null)] {
        let b = json!({"session_id": "s1", "sandbox_mode": "read_only", "approval_policy": "granular", "source_trust": t, "actor": {"owner": null}});
        let out: Value = serde_json::from_slice(&confine_agent_body(&a, BodyRule::Exec, b.to_string().as_bytes()).unwrap()).unwrap();
        assert_eq!(out["source_trust"], "agent", "{t}");
        assert_eq!(out["actor"], "agent:coder");
    }

    // Through the router, both routes: the tagged form never runs unclamped.
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "read_only").await;
    let mut body = write_req("s1", "a.txt");
    body["sandbox_mode"] = json!({"workspace_write": null});
    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(body)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{resp}");
    let tc = json!({"tool": "write", "args": {"path": "a.txt", "content": "x"}, "session_id": "s1", "actor": "a",
        "source_trust": "agent", "sandbox_mode": {"container": null}, "approval_policy": "granular"});
    let (st, resp) = call(&e.app, "POST", "/api/tools/call", Some(&tok), Some(tc)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{resp}");
    assert!(e.db.list_approvals().unwrap().is_empty(), "nothing may reach the sandbox");
}

/// Guard: on the policy-only fallback tier agents cannot run tools at all
/// (read-only commands need no approval there). The owner still can.
#[tokio::test]
async fn agents_cannot_run_tools_without_an_os_sandbox() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    crate::sandbox::set_tier_override_for_test(Some(crate::sandbox::fallback_tier_for_test()));
    let mut cat = write_req("s1", "x");
    cat["tool_name"] = json!("shell_exec");
    cat["command"] = json!("cat note.txt");
    let (st, body) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(cat)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    let tc = json!({"tool": "read", "args": {"path": "a.txt"}, "session_id": "s1", "actor": "a",
        "source_trust": "agent", "sandbox_mode": "read_only", "approval_policy": "granular"});
    let (st, body) = call(&e.app, "POST", "/api/tools/call", Some(&tok), Some(tc)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(call(&e.app, "GET", "/api/health", Some(&tok), None).await.0, StatusCode::OK);
    let (st, body) = call(&e.app, "POST", "/api/sandbox/exec", Some(ROOT), Some(write_req("s9", "o.txt"))).await;
    assert_eq!(st, StatusCode::OK, "owner keeps working: {body}");
    crate::sandbox::set_tier_override_for_test(None);
}

/// Guard: option values are path-checked (`--opt=path`, `-fpath`, `k=path`)
/// for every caller, before anything runs.
#[tokio::test]
async fn option_attached_paths_are_confined() {
    let e = env();
    for cmd in [
        "wc --files0-from=../auth-token",
        "date -f../auth-token",
        "head -n1 --file=../auth-token",
        "cat if=../auth-token",
    ] {
        let mut b = write_req("s9", "x");
        b["tool_name"] = json!("shell_exec");
        b["command"] = json!(cmd);
        b["sandbox_mode"] = json!("read_only");
        let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(ROOT), Some(b)).await;
        assert_eq!(st, StatusCode::OK);
        let v = j(&resp);
        // Read-only commands run without approval, so the check must stop them.
        assert_eq!(v["status"], "blocked_confinement", "{cmd}: {resp}");
        assert!(!resp.contains(ROOT), "{cmd}");
    }
    let ws = e.data_dir.join("workspace");
    std::fs::create_dir_all(&ws).unwrap();
    for ok in ["--files0-from=list.txt", "-fdates.txt", "-n1", "--color=auto", "-la"] {
        assert!(crate::sandbox::validate_command_args_confined(&ws, &["x", ok]).is_ok(), "{ok}");
    }
    for bad in ["--files0-from=../auth-token", "-f../auth-token", "-I/etc", "if=../x", "--x=\"../y\""] {
        assert!(crate::sandbox::validate_command_args_confined(&ws, &["x", bad]).is_err(), "{bad}");
    }
}

/// Guard: a tool that runs programs needs `sandbox.exec` even on /tools/call.
#[tokio::test]
async fn tools_call_bash_needs_sandbox_exec() {
    let e = env();
    let (tok, _) = agent(&e, "s1", &["tools.call"], "workspace_write").await;
    let ctx = |tool: &str, args: Value| {
        json!({"tool": tool, "args": args, "session_id": "s1", "actor": "a",
            "source_trust": "agent", "sandbox_mode": "workspace_write", "approval_policy": "granular"})
    };
    for (tool, args) in [
        ("bash", json!({"command": "ls"})),
        ("shell_exec", json!({"cmd": "ls"})),
        ("run_shell_command", json!({"command": "ls"})),
        ("Bash", json!({"command": "ls"})),
        ("diagnostics", json!({})),
    ] {
        let (st, body) = call(&e.app, "POST", "/api/tools/call", Some(&tok), Some(ctx(tool, args))).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{tool}: {body}");
    }
    let (st, body) = call(&e.app, "POST", "/api/tools/call", Some(&tok), Some(ctx("read", json!({"path": "a.txt"})))).await;
    assert_eq!(st, StatusCode::OK, "file tools stay allowed: {body}");
    let mut tagged = ctx("read", json!({}));
    tagged["tool"] = json!({"bash": null});
    let (st, _) = call(&e.app, "POST", "/api/tools/call", Some(&tok), Some(tagged)).await;
    assert_eq!(st, StatusCode::BAD_REQUEST);
    let (tok2, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let (st, body) = call(&e.app, "POST", "/api/tools/call", Some(&tok2), Some(ctx("bash", json!({"command": "mkdir d"})))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    assert_eq!(j(&body)["status"], "approval_required");
}

/// Guard: one agent session cannot flood the owner's approvals or inbox.
#[tokio::test]
async fn agent_floods_are_capped() {
    let e = env();
    let (tok, _) = agent(&e, "s1", ALL_CAPS, "workspace_write").await;
    let max = crate::sandbox::MAX_OPEN_AGENT_APPROVALS as usize;
    for i in 0..max {
        agent_request_approval(&e, &tok, write_req("s1", &format!("f{i}.txt"))).await;
    }
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok), Some(write_req("s1", "over.txt"))).await;
    assert_eq!(j(&resp)["status"], "blocked_policy", "{resp}");
    assert_eq!(e.db.list_approvals().unwrap().len(), max);
    // The owner is not limited.
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(ROOT), Some(write_req("s1", "owner.txt"))).await;
    assert_eq!(j(&resp)["status"], "approval_required", "{resp}");

    for i in 0..MAX_OPEN_AGENT_CARDS {
        let card = json!({"kind": "question", "title": format!("q{i}"), "summary": "s"});
        let (st, body) = call(&e.app, "POST", "/api/inbox/cards", Some(&tok), Some(card)).await;
        assert_eq!(st, StatusCode::CREATED, "{body}");
    }
    let card = json!({"kind": "question", "title": "over", "summary": "s"});
    let (st, _) = call(&e.app, "POST", "/api/inbox/cards", Some(&tok), Some(card)).await;
    assert_eq!(st, StatusCode::TOO_MANY_REQUESTS);
    let card = json!({"session_id": "s1", "kind": "question", "title": "owner", "summary": "s"});
    let (st, _) = call(&e.app, "POST", "/api/inbox/cards", Some(ROOT), Some(card)).await;
    assert_eq!(st, StatusCode::CREATED);
}

// ---------------------------------------------------------------------------
// Owner review: pairing fail-closed + rate limit, startup link, approvals
// bound to the requesting actor
// ---------------------------------------------------------------------------

/// Guard: pairing is loopback-only and fails closed. No peer address
/// (ConnectInfo missing) is 403, never assumed local; a LAN peer is 403.
/// Refused attempts do not use up the code.
#[tokio::test]
async fn pairing_fails_closed_without_peer_and_refuses_non_loopback() {
    let e = env();
    let (code, _) = mint_pairing_code(&e.db).unwrap();
    let (st, body) = pair_from(&e.app, &code, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "no ConnectInfo: {body}");
    for peer in [
        std::net::SocketAddr::from(([192, 168, 1, 20], 50_000)),
        std::net::SocketAddr::from(([10, 0, 0, 2], 50_000)),
        "[fe80::1]:50000".parse().unwrap(),
    ] {
        let (st, body) = pair_from(&e.app, &code, Some(peer)).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{peer}: {body}");
        assert!(!body.contains("hpo_"), "{body}");
    }
    // IPv4-mapped loopback and ::1 are local.
    let (st, body) = pair_from(&e.app, &code, Some("[::ffff:127.0.0.1]:50000".parse().unwrap())).await;
    assert_eq!(st, StatusCode::OK, "the refused attempts must not have used the code: {body}");
    let (code2, _) = mint_pairing_code(&e.db).unwrap();
    let (st, _) = pair_from(&e.app, &code2, Some("[::1]:50000".parse().unwrap())).await;
    assert_eq!(st, StatusCode::OK);
}

/// Guard: pairing attempts are rate limited. Wrong secrets for a live code
/// burn it after `PAIRING_MAX_FAILED_PER_CODE`; attempts naming no live code
/// are refused (429) after `PAIRING_MAX_FAILED_GLOBAL`, and that limit cannot
/// lock the owner out: a fresh `harnessd pair` link still works at once.
#[tokio::test]
async fn pairing_attempts_are_rate_limited_without_locking_out_the_owner() {
    let e = env();
    // Per code.
    let (code, _) = mint_pairing_code(&e.db).unwrap();
    let wrong = format!("{}{}", &code[..PAIRING_ID_LEN], "0".repeat(PAIRING_CODE_LEN - PAIRING_ID_LEN));
    for _ in 0..PAIRING_MAX_FAILED_PER_CODE {
        assert_eq!(pair(&e.app, &wrong).await.0, StatusCode::UNAUTHORIZED);
    }
    let (st, body) = pair(&e.app, &code).await;
    assert_eq!(st, StatusCode::UNAUTHORIZED, "burned after too many wrong secrets: {body}");

    // Global: junk that names no live code.
    let (unused, _) = mint_pairing_code(&e.db).unwrap();
    let junk = |i: i64| format!("{:096x}", i + 1);
    let mut n = 0;
    loop {
        let (st, _) = pair(&e.app, &junk(n)).await;
        if st == StatusCode::TOO_MANY_REQUESTS {
            break;
        }
        assert_eq!(st, StatusCode::UNAUTHORIZED);
        n += 1;
        assert!(n <= PAIRING_MAX_FAILED_GLOBAL + PAIRING_MAX_FAILED_PER_CODE, "never limited");
    }
    // The wrong secrets went to the per-code counter only; the one global
    // failure so far is the burned code's correct secret (no longer live).
    assert_eq!(n, PAIRING_MAX_FAILED_GLOBAL - 1, "limit hit after exactly the global budget");
    // Malformed and empty codes are limited too; nothing resets the limit over HTTP.
    assert_eq!(pair(&e.app, "abc").await.0, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(pair(&e.app, "").await.0, StatusCode::TOO_MANY_REQUESTS);
    // A live code still works while limited: an earlier one, and a new one
    // from `harnessd pair` (which is `mint_pairing_code` on the same DB).
    assert_eq!(pair(&e.app, &unused).await.0, StatusCode::OK);
    let (fresh, _) = mint_pairing_code(&e.db).unwrap();
    let (st, body) = pair(&e.app, &fresh).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    // The window is bounded: once the failures age out, unknown codes are
    // checked again (401, not 429).
    e.db.with_conn(|c| {
        c.execute("UPDATE pairing_failures SET at_unix = at_unix - ?1", params![PAIRING_FAILURE_WINDOW_SECS + 1])?;
        Ok(())
    })
    .unwrap();
    assert_eq!(pair(&e.app, &junk(999)).await.0, StatusCode::UNAUTHORIZED);
}

/// Guard: the startup link is minted only while no browser is paired. An
/// owner who lost the browser session still gets in with `harnessd pair`.
#[tokio::test]
async fn startup_pairing_link_only_until_a_browser_is_paired() {
    let e = env();
    let (first, _) = startup_pairing_code(&e.db).unwrap().expect("first run prints a link");
    let (st, body) = pair(&e.app, &first).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let pid = j(&body)["principal_id"].as_str().unwrap().to_string();
    assert!(startup_pairing_code(&e.db).unwrap().is_none(), "no link once a browser is paired");
    let codes_before: i64 = e.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM pairing_codes", [], |r| r.get(0))?)).unwrap();
    assert!(startup_pairing_code(&e.db).unwrap().is_none());
    let codes_after: i64 = e.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM pairing_codes", [], |r| r.get(0))?)).unwrap();
    assert_eq!(codes_before, codes_after, "a restart with a paired browser mints nothing");
    // Lost the browser (its session is still active): `harnessd pair` works.
    let (again, _) = mint_pairing_code(&e.db).unwrap();
    let (st, _) = pair(&e.app, &again).await;
    assert_eq!(st, StatusCode::OK);
    // All browsers revoked: the next start prints a link again.
    for p in list(&e.db).unwrap() {
        if p["kind"] == "owner_session" {
            revoke(&e.db, p["id"].as_str().unwrap()).unwrap();
        }
    }
    let _ = pid;
    assert!(startup_pairing_code(&e.db).unwrap().is_some());
}

fn sandbox_req(actor: &str, session: &str, file: &str, code: Option<String>) -> crate::sandbox::ToolExecRequest {
    crate::sandbox::ToolExecRequest {
        session_id: session.into(),
        actor: actor.into(),
        tool_name: "file_write".into(),
        command: format!("{} hello", file),
        source_trust: "agent".into(),
        sandbox_mode: SandboxMode::WorkspaceWrite,
        approval_policy: crate::sandbox::ApprovalPolicy::Granular,
        approval_code: code,
        approver: None,
    }
}

/// Guard: an approval is bound to the server-derived requester. Agent B in
/// the SAME session cannot use agent A's approval, by approval_id or by code
/// (in-process, or the owner sending A's code with a spoofed `actor`); A can.
/// `list_approvals` and the inbox card show who asked.
#[tokio::test]
async fn approvals_are_bound_to_the_requesting_agent() {
    let e = env();
    let ws = e.data_dir.join("workspace");
    let (tok_a, _) = agent_named(&e, "coder", "s1", ALL_CAPS, "workspace_write").await;
    let (tok_b, _) = agent_named(&e, "other", "s1", ALL_CAPS, "workspace_write").await;

    // By id.
    let id = agent_request_approval(&e, &tok_a, write_req("s1", "a.txt")).await;
    let row = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id.as_str()).unwrap();
    assert_eq!(row["requested_by"], "agent:coder", "{row}");
    owner_approve(&e, &id, json!({})).await;
    let mut retry = write_req("s1", "a.txt");
    retry["approval_id"] = json!(id);
    let (st, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok_b), Some(retry.clone())).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert_eq!(j(&resp)["status"], "approval_required", "agent B used A's approval: {resp}");
    assert!(!ws.join("a.txt").exists());
    let row = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id.as_str()).unwrap();
    assert!(row["consumed_at"].is_null(), "B's attempt must not use it up: {row}");
    // Also via /api/tools/call.
    let tc = json!({"tool": "write", "args": {"path": "a.txt", "content": "hello"}, "session_id": "s1", "actor": "x",
        "source_trust": "agent", "sandbox_mode": "workspace_write", "approval_policy": "granular", "approval_id": id});
    let (_, resp) = call(&e.app, "POST", "/api/tools/call", Some(&tok_b), Some(tc)).await;
    assert_ne!(j(&resp)["status"], "executed", "{resp}");
    // A can.
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&tok_a), Some(retry)).await;
    assert_eq!(j(&resp)["status"], "executed", "{resp}");

    // By code. A asks; B (in-process, actor agent:other) brings A's code.
    let id2 = agent_request_approval(&e, &tok_a, write_req("s1", "b.txt")).await;
    let code2 = pending_code(&e.db, &id2);
    let r = crate::sandbox::execute_sandboxed_tool_at(&e.db, &ws, &sandbox_req("agent:other", "s1", "b.txt", Some(code2.clone())), None)
        .await
        .unwrap();
    assert_eq!(r.status, "blocked_approval_mismatch", "{}", r.reason);
    // The owner sending A's code with `actor: agent:coder` is stamped as `owner`.
    let mut owner_body = write_req("s1", "b.txt");
    owner_body["actor"] = json!("agent:coder");
    owner_body["approval_code"] = json!(code2);
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(ROOT), Some(owner_body)).await;
    assert_eq!(j(&resp)["status"], "blocked_approval_mismatch", "{resp}");
    assert!(!ws.join("b.txt").exists());
    let row = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id2.as_str()).unwrap();
    assert_eq!(row["status"], "pending", "a mismatched code is not used up: {row}");
    // A's own in-process request with the code runs.
    let r = crate::sandbox::execute_sandboxed_tool_at(&e.db, &ws, &sandbox_req("agent:coder", "s1", "b.txt", Some(code2)), None)
        .await
        .unwrap();
    assert_eq!(r.status, "executed", "{}", r.reason);

    // The inbox card names the requester.
    let id3 = agent_request_approval(&e, &tok_b, write_req("s1", "c.txt")).await;
    let inbox = crate::inbox::InboxState::open(&e.data_dir.join("harness.db"), ROOT).unwrap();
    let snap = serde_json::to_value(inbox.snapshot(&e.db).unwrap()).unwrap().to_string();
    assert!(snap.contains("asked by agent:other"), "{snap}");
    let _ = id3;
}

/// Guard: owner approvals are bound to the stable `owner` actor, not to one
/// browser session: an owner who re-pairs (new browser, old one revoked)
/// can still use an approval asked from the old browser, by id and by code.
#[tokio::test]
async fn owner_approvals_survive_re_pairing() {
    let e = env();
    let ws = e.data_dir.join("workspace");
    let (c1, _) = mint_pairing_code(&e.db).unwrap();
    let v1 = j(&pair(&e.app, &c1).await.1);
    let (t1, p1) = (v1["token"].as_str().unwrap().to_string(), v1["principal_id"].as_str().unwrap().to_string());

    let mut body = write_req("s1", "o1.txt");
    body["actor"] = json!("web_reader_agent");
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&t1), Some(body.clone())).await;
    let id = j(&resp)["approval"]["id"].as_str().unwrap().to_string();
    let mut body2 = write_req("s1", "o2.txt");
    body2["actor"] = json!("someone");
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&t1), Some(body2.clone())).await;
    let id2 = j(&resp)["approval"]["id"].as_str().unwrap().to_string();
    for i in [&id, &id2] {
        let row = e.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == i.as_str()).unwrap();
        assert_eq!(row["requested_by"], "owner", "{row}");
    }

    // Browser 1 is lost (revoked); browser 2 pairs with `harnessd pair`.
    assert!(revoke(&e.db, &p1).unwrap());
    let (c2, _) = mint_pairing_code(&e.db).unwrap();
    let t2 = j(&pair(&e.app, &c2).await.1)["token"].as_str().unwrap().to_string();

    // By id: decide from browser 2, then resend.
    let code = pending_code(&e.db, &id);
    let (st, _) = call(&e.app, "POST", &format!("/api/approvals/{}/decide", code), Some(&t2), Some(json!({"decision": "approved"}))).await;
    assert_eq!(st, StatusCode::OK);
    body["approval_id"] = json!(id);
    body["actor"] = json!("anything");
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(&t2), Some(body)).await;
    assert_eq!(j(&resp)["status"], "executed", "{resp}");
    // By code, from browser 2 and from the root token alike.
    body2["approval_code"] = json!(pending_code(&e.db, &id2));
    let (_, resp) = call(&e.app, "POST", "/api/sandbox/exec", Some(ROOT), Some(body2)).await;
    assert_eq!(j(&resp)["status"], "executed", "{resp}");
    assert!(ws.join("o1.txt").exists() && ws.join("o2.txt").exists());
    let row = &e.db.list_audit_log().unwrap()[0];
    assert_eq!(row["actor"], "owner", "owner actor is server-derived: {row}");
}

/// Guard: approvals pending across the upgrade fail closed. Rows from before
/// `requested_by` existed are expired (pending) or marked used (approved),
/// and cannot be used by id afterwards.
#[tokio::test]
async fn approvals_from_before_the_upgrade_fail_closed() {
    let e = env();
    let exp = (chrono::Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
    let (pending, _) = e.db.create_pending_bound_approval("s1", "x", Some("h1"), "medium", &exp).unwrap();
    let (approved, code) = e.db.create_pending_bound_approval("s1", "y", Some("h2"), "medium", &exp).unwrap();
    assert!(matches!(e.db.decide_approval(&code, "approved", "owner", None).unwrap(), crate::db::ApprovalOutcome::Decided(_)));
    // Roll the schema back to before this change, then reopen (migrates).
    e.db.with_conn(|c| {
        c.execute_batch("ALTER TABLE approvals DROP COLUMN requested_by;")?;
        Ok(())
    })
    .unwrap();
    let db = Database::open(&e.data_dir.join("harness.db")).unwrap();
    let rows = db.list_approvals().unwrap();
    let get = |id: &Value| rows.iter().find(|a| a["id"] == *id).unwrap().clone();
    assert_eq!(get(&pending["id"])["status"], "expired");
    assert!(!get(&approved["id"])["consumed_at"].is_null());
    assert_eq!(
        db.consume_granted_approval(approved["id"].as_str().unwrap(), "s1", "h2").unwrap(),
        crate::db::GrantOutcome::AlreadyUsed
    );
}

mod delegation;
