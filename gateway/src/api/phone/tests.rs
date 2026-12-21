//! Phone approvals and lanes, through the real router (`build_router` with
//! the auth middleware) unless a test says otherwise. Each guard has a test
//! that fails when the guard is removed; the PR lists the mutation runs.

use super::*;
use crate::principal::{sha256_hex, AgentPrincipal, DevicePrincipal, OwnerPrincipal, Principal};
use axum::body::Body;
use axum::extract::Request;
use axum::middleware::Next;
use chrono::Duration;
use rusqlite::params;
use serde_json::Value;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootPHONEtestdatadirtoken0123456789abcdef";

struct Env {
    _dir: tempfile::TempDir,
    state: AppState,
    app: Router,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data_dir.clone();
    cfg.db_path = data_dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    let state = AppState {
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
    };
    let app = crate::api::build_router(state.clone());
    Env { _dir: dir, state, app }
}

async fn call(app: &Router, method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> (StatusCode, String) {
    let mut b = axum::http::Request::builder().method(method).uri(uri).header("host", "127.0.0.1:7700");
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

/// Issue a phone token through the owner route. Returns (token, device id).
async fn phone(e: &Env, scopes: &[&str]) -> (String, String) {
    let (st, body) = call(
        &e.app,
        "POST",
        "/api/principals/devices",
        Some(ROOT),
        Some(json!({ "name": "Test phone", "scopes": scopes })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let v = j(&body);
    (v["token"].as_str().unwrap().to_string(), v["device"]["id"].as_str().unwrap().to_string())
}

const BOTH: &[&str] = &["read_approvals", "decide_approvals"];

/// A pending approval; returns (id, code).
fn approval(e: &Env, session: &str, summary: &str, risk: &str, minutes: i64) -> (String, String) {
    let exp = (Utc::now() + Duration::minutes(minutes)).to_rfc3339();
    let (rec, code) = e.state.db.create_pending_approval(session, summary, risk, &exp).unwrap();
    (rec["id"].as_str().unwrap().to_string(), code)
}

fn status_of(e: &Env, id: &str) -> (String, Option<String>) {
    let a = e.state.db.list_approvals().unwrap().into_iter().find(|a| a["id"] == id).unwrap();
    (a["status"].as_str().unwrap().to_string(), a["decided_by"].as_str().map(String::from))
}

fn failures(e: &Env) -> i64 {
    e.state
        .db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM approval_failures", [], |r| r.get(0))?))
        .unwrap()
}

async fn list(e: &Env, tok: &str) -> Vec<Value> {
    let (st, body) = call(&e.app, "GET", "/api/phone/approvals", Some(tok), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    j(&body)["approvals"].as_array().unwrap().clone()
}

fn hash_in(cards: &[Value], id: &str) -> String {
    cards.iter().find(|c| c["id"] == id).unwrap()["payload_hash"].as_str().unwrap().to_string()
}

async fn decide(e: &Env, tok: &str, id: &str, body: Value) -> (StatusCode, String) {
    call(&e.app, "POST", &format!("/api/phone/approvals/{}/decide", id), Some(tok), Some(body)).await
}

// ---------------------------------------------------------------------------

/// Guard: deny-by-default device allowlist, and the `Principal` extractor.
/// A phone with every scope is 403 on every other route, including every
/// route whose handler takes `Principal` or `OwnerOnly`.
#[tokio::test]
async fn phone_is_refused_everywhere_but_its_routes() {
    let e = env();
    let (tok, _) = phone(&e, BOTH).await;
    let body = json!({ "session_id": "s1", "decision": "approved", "code": "ABCDEF123456", "payload_hash": "x" });
    let denied: &[(&str, &str)] = &[
        ("GET", "/api/approvals"),
        ("POST", "/api/approvals/ABCDEF123456/decide"),
        ("GET", "/api/inbox"),
        ("GET", "/api/inbox/stream"),
        ("GET", "/api/inbox/lanes"),
        ("POST", "/api/inbox/cards"),
        ("POST", "/api/inbox/cards/x/decide"),
        ("POST", "/api/inbox/cards/x/secret"),
        ("POST", "/api/inbox/cards/x/answer"),
        ("POST", "/api/tools/call"),
        ("POST", "/api/sandbox/exec"),
        ("GET", "/api/principals"),
        ("POST", "/api/principals/agents"),
        ("POST", "/api/principals/devices"),
        ("DELETE", "/api/principals/x"),
        ("GET", "/v1/models"),
        ("POST", "/v1/chat/completions"),
        ("GET", "/api/sessions"),
        ("POST", "/api/providers/key"),
        ("GET", "/api/audit"),
        // Handlers that take `Principal`.
        ("POST", "/api/memory/curated/propose"),
        ("POST", "/api/worktrees/agents/claim-device"),
        ("POST", "/api/worktrees/agents/release-device"),
        ("POST", "/api/egress/proxy"),
        ("GET", "/api/openspec/changes"),
        ("POST", "/api/openspec/changes/x/decide"),
        ("GET", "/api/memory/curated"),
        ("GET", "/api/worktrees/agents"),
        ("GET", "/api/egress/manifest"),
        ("GET", "/api/phone/approvals/x/decide"),
        ("POST", "/api/phone/approvals"),
    ];
    for (m, uri) in denied {
        let (st, resp) = call(&e.app, m, uri, Some(&tok), Some(body.clone())).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}: {resp}");
    }
    // Near misses that match no API route: never a success (the static
    // file fallback answers them, outside the API).
    for (m, uri) in [
        ("POST", "/api/phone/approvals//decide"),
        ("POST", "/api/phone/approvals/a/b/decide"),
        ("POST", "/api/phone/approvals/x/decide/"),
    ] {
        let (st, resp) = call(&e.app, m, uri, Some(&tok), Some(body.clone())).await;
        assert!(!st.is_success(), "{m} {uri}: {st} {resp}");
    }
    assert_eq!(call(&e.app, "GET", "/api/health", Some(&tok), None).await.0, StatusCode::OK);
    assert_eq!(call(&e.app, "GET", "/api/phone/approvals", Some(&tok), None).await.0, StatusCode::OK);
}

fn with_principal(router: Router, p: Principal) -> Router {
    router.layer(axum::middleware::from_fn(move |mut req: Request, next: Next| {
        let p = p.clone();
        async move {
            req.extensions_mut().insert(p);
            next.run(req).await
        }
    }))
}

fn a_device(scopes: Vec<DeviceScope>) -> Principal {
    Principal::Device(DevicePrincipal { id: "d1d2d3d4-0000".into(), name: "p".into(), scopes, expires_at: i64::MAX })
}

fn an_agent() -> Principal {
    Principal::Agent(AgentPrincipal {
        id: "a1".into(),
        agent_id: "coder".into(),
        session_id: "s1".into(),
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
    })
}

async fn oneshot(app: &Router, method: &str, uri: &str, body: Value) -> StatusCode {
    let req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    app.clone().oneshot(req).await.unwrap().status()
}

/// Guard (handler level, no middleware): `Principal` and `OwnerOnly`
/// refuse phones; `PhoneCaller` refuses agents.
#[tokio::test]
async fn extractors_refuse_the_wrong_caller() {
    async fn any(_p: Principal) -> &'static str {
        "ok"
    }
    async fn owner(_o: OwnerOnly) -> &'static str {
        "ok"
    }
    async fn ph(_p: PhoneCaller) -> &'static str {
        "ok"
    }
    let r = || Router::new().route("/p", get(any)).route("/o", get(owner)).route("/ph", get(ph));
    let dev = with_principal(r(), a_device(vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals]));
    assert_eq!(oneshot(&dev, "GET", "/p", json!({})).await, StatusCode::FORBIDDEN);
    assert_eq!(oneshot(&dev, "GET", "/o", json!({})).await, StatusCode::FORBIDDEN);
    assert_eq!(oneshot(&dev, "GET", "/ph", json!({})).await, StatusCode::OK);
    let ag = with_principal(r(), an_agent());
    assert_eq!(oneshot(&ag, "GET", "/ph", json!({})).await, StatusCode::FORBIDDEN);
    let own = with_principal(r(), Principal::Owner(OwnerPrincipal { session_id: None }));
    assert_eq!(oneshot(&own, "GET", "/ph", json!({})).await, StatusCode::OK);
}

/// Guard: OwnerOnly on the device issue route and on lanes, checked on the
/// handlers themselves (the middleware also refuses these callers).
#[tokio::test]
async fn issue_and_lanes_handlers_are_owner_only() {
    let e = env();
    let issue = json!({ "name": "x", "scopes": ["read_approvals"] });
    for p in [a_device(vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals]), an_agent()] {
        let app = with_principal(
            Router::new().nest("/api", crate::principal::routes().merge(routes())).with_state(e.state.clone()),
            p,
        );
        assert_eq!(oneshot(&app, "POST", "/api/principals/devices", issue.clone()).await, StatusCode::FORBIDDEN);
        assert_eq!(oneshot(&app, "GET", "/api/inbox/lanes", json!({})).await, StatusCode::FORBIDDEN);
    }
    let rows = crate::principal::list_devices(&e.state.db).unwrap();
    assert!(rows.is_empty(), "a non-owner issued a phone token: {rows:?}");
}

/// Guard: the middleware's scope check, isolated with stand-in handlers
/// that do not check scopes themselves.
#[tokio::test]
async fn middleware_checks_device_scopes() {
    let e = env();
    async fn ok() -> &'static str {
        "ok"
    }
    let app = Router::new()
        .route("/api/phone/approvals", get(ok))
        .route("/api/phone/approvals/{id}/decide", post(ok))
        .route("/api/inbox", get(ok))
        .layer(axum::middleware::from_fn_with_state(e.state.clone(), crate::auth::auth_middleware));
    let (read, _) = phone(&e, &["read_approvals"]).await;
    let (dec, _) = phone(&e, &["decide_approvals"]).await;
    assert_eq!(call(&app, "GET", "/api/phone/approvals", Some(&read), None).await.0, StatusCode::OK);
    assert_eq!(call(&app, "POST", "/api/phone/approvals/x/decide", Some(&read), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&app, "GET", "/api/phone/approvals", Some(&dec), None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&app, "POST", "/api/phone/approvals/x/decide", Some(&dec), None).await.0, StatusCode::OK);
    assert_eq!(call(&app, "GET", "/api/inbox", Some(&read), None).await.0, StatusCode::FORBIDDEN);
}

/// Scopes through the real handlers.
#[tokio::test]
async fn scopes_limit_what_a_phone_can_do() {
    let e = env();
    let (id, code) = approval(&e, "s1", "shell_exec: echo hi", "low", 10);
    let (read, _) = phone(&e, &["read_approvals"]).await;
    let cards = list(&e, &read).await;
    let h = hash_in(&cards, &id);
    let (st, _) = decide(&e, &read, &id, json!({ "payload_hash": h, "code": code, "decision": "approved" })).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(status_of(&e, &id).0, "pending");
    let (dec, _) = phone(&e, &["decide_approvals"]).await;
    assert_eq!(call(&e.app, "GET", "/api/phone/approvals", Some(&dec), None).await.0, StatusCode::FORBIDDEN);
    let (st, body) = decide(&e, &dec, &id, json!({ "payload_hash": h, "code": code, "decision": "approved" })).await;
    assert_eq!(st, StatusCode::OK, "{body}");
}

#[tokio::test]
async fn issuing_refuses_unknown_scopes_and_bad_ttl() {
    let e = env();
    for (body, want) in [
        (json!({ "name": "p", "scopes": ["admin"] }), StatusCode::UNPROCESSABLE_ENTITY),
        (json!({ "name": "p", "scopes": ["read_approvals", "tools.call"] }), StatusCode::UNPROCESSABLE_ENTITY),
        (json!({ "name": "p", "scopes": ["read_approvals"], "approver": "x" }), StatusCode::UNPROCESSABLE_ENTITY),
        (json!({ "name": "p", "scopes": [] }), StatusCode::BAD_REQUEST),
        (json!({ "name": "", "scopes": ["read_approvals"] }), StatusCode::BAD_REQUEST),
        (json!({ "name": "p", "scopes": ["read_approvals"], "ttl_days": 31 }), StatusCode::BAD_REQUEST),
        (json!({ "name": "p", "scopes": ["read_approvals"], "ttl_days": 0 }), StatusCode::BAD_REQUEST),
    ] {
        let (st, resp) = call(&e.app, "POST", "/api/principals/devices", Some(ROOT), Some(body.clone())).await;
        assert_eq!(st, want, "{body}: {resp}");
    }
    assert!(crate::principal::list_devices(&e.state.db).unwrap().is_empty());
    // Default 7 days, max 30.
    let (st, resp) = call(
        &e.app,
        "POST",
        "/api/principals/devices",
        Some(ROOT),
        Some(json!({ "name": "p", "scopes": ["read_approvals"], "ttl_days": 30 })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{resp}");
    let (_, resp) = call(&e.app, "POST", "/api/principals/devices", Some(ROOT), Some(json!({ "name": "q", "scopes": ["read_approvals"] }))).await;
    let exp = j(&resp)["device"]["expires_at"].as_i64().unwrap();
    let want = Utc::now().timestamp() + 7 * 86_400;
    assert!((exp - want).abs() < 60, "{exp} vs {want}");
}

/// Guard: revoked_at and expires_at are honoured.
#[tokio::test]
async fn revoked_and_expired_phones_are_401() {
    let e = env();
    let (tok, id) = phone(&e, BOTH).await;
    assert_eq!(call(&e.app, "GET", "/api/phone/approvals", Some(&tok), None).await.0, StatusCode::OK);
    let (st, _) = call(&e.app, "DELETE", &format!("/api/principals/{}", id), Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(call(&e.app, "GET", "/api/phone/approvals", Some(&tok), None).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(call(&e.app, "GET", "/api/health", Some(&tok), None).await.0, StatusCode::UNAUTHORIZED);
    // Revoking again reports nothing active.
    assert_eq!(call(&e.app, "DELETE", &format!("/api/principals/{}", id), Some(ROOT), None).await.0, StatusCode::NOT_FOUND);

    let (tok2, id2) = phone(&e, BOTH).await;
    e.state
        .db
        .with_conn(|c| {
            c.execute("UPDATE device_tokens SET expires_at = ?1 WHERE id = ?2", params![Utc::now().timestamp() - 1, id2])?;
            Ok(())
        })
        .unwrap();
    assert_eq!(call(&e.app, "GET", "/api/phone/approvals", Some(&tok2), None).await.0, StatusCode::UNAUTHORIZED);
}

/// Agents (every capability) are 403 on phone and device routes.
#[tokio::test]
async fn agents_cannot_use_phone_or_device_routes() {
    let e = env();
    let (_, resp) = call(
        &e.app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({ "agent_id": "coder", "session_id": "s1",
            "caps": ["tools.call", "sandbox.exec", "inbox.cards", "memory.propose", "devices", "egress.proxy"] })),
    )
    .await;
    let atok = j(&resp)["token"].as_str().unwrap().to_string();
    let (id, code) = approval(&e, "s1", "shell_exec: echo hi", "low", 10);
    for (m, uri) in [
        ("GET", "/api/phone/approvals".to_string()),
        ("POST", format!("/api/phone/approvals/{}/decide", id)),
        ("POST", "/api/principals/devices".to_string()),
        ("GET", "/api/inbox/lanes".to_string()),
    ] {
        let body = json!({ "payload_hash": "x", "code": code, "decision": "approved", "name": "p", "scopes": ["read_approvals"] });
        let (st, r) = call(&e.app, m, &uri, Some(&atok), Some(body)).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}: {r}");
    }
    assert_eq!(status_of(&e, &id).0, "pending");
}

/// Guard: the phone list never carries an approval code, a token hash,
/// question or secret cards, or expired approvals.
#[tokio::test]
async fn phone_responses_hold_no_codes_or_hashes() {
    let e = env();
    let (st, issued) = call(&e.app, "POST", "/api/principals/devices", Some(ROOT), Some(json!({ "name": "p", "scopes": BOTH }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let tok = j(&issued)["token"].as_str().unwrap().to_string();
    assert!(!issued.contains(&sha256_hex(&tok)), "{issued}");

    let (live, code) = approval(&e, "s1", "shell_exec: rm -rf build", "high", 10);
    let (old, old_code) = approval(&e, "s1", "shell_exec: echo old", "low", -5);
    let q = e
        .state
        .inbox
        .create_card("s1", crate::inbox::InboxCardKind::Question, "Which branch?", "QUESTION-SENTINEL", None, 15, &e.state.vault)
        .unwrap();
    let (st, body) = call(&e.app, "GET", "/api/phone/approvals", Some(&tok), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(!body.contains(&code) && !body.contains(&old_code), "code leaked to phone: {body}");
    assert!(!body.contains("\"code\""), "{body}");
    assert!(!body.contains("QUESTION-SENTINEL") && !body.contains(&q.id), "{body}");
    let cards = j(&body)["approvals"].as_array().unwrap().clone();
    assert_eq!(cards.len(), 1, "{body}");
    assert_eq!(cards[0]["id"], live.as_str());
    assert_eq!(cards[0]["risk"], "high");
    assert!(!body.contains(&old));

    let (_, plist) = call(&e.app, "GET", "/api/principals", Some(ROOT), None).await;
    assert!(!plist.contains(&tok) && !plist.contains(&sha256_hex(&tok)) && !plist.contains("token_sha256"), "{plist}");
    assert!(j(&plist).as_array().unwrap().iter().any(|p| p["kind"] == "device"), "{plist}");

    // The decide response has no code either.
    let h = hash_in(&cards, &live);
    let (st, resp) = decide(&e, &tok, &live, json!({ "payload_hash": h, "code": code, "decision": "denied" })).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert!(!resp.contains(&code), "{resp}");
}

/// Guard: payload_hash is checked before the code, so a wrong hash leaves
/// the approval pending and does not count as a failed code.
#[tokio::test]
async fn wrong_payload_hash_changes_nothing() {
    let e = env();
    let (tok, _) = phone(&e, BOTH).await;
    let (id, code) = approval(&e, "s1", "shell_exec: echo hi", "low", 10);
    let before = failures(&e);
    let (st, resp) = decide(&e, &tok, &id, json!({ "payload_hash": "0".repeat(64), "code": code, "decision": "approved" })).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert_eq!(status_of(&e, &id).0, "pending");
    assert_eq!(failures(&e), before);
}

#[tokio::test]
async fn wrong_code_is_refused() {
    let e = env();
    let (tok, _) = phone(&e, BOTH).await;
    let (id, _code) = approval(&e, "s1", "shell_exec: echo hi", "low", 10);
    let h = hash_in(&list(&e, &tok).await, &id);
    let (st, resp) = decide(&e, &tok, &id, json!({ "payload_hash": h, "code": "000000000000", "decision": "approved" })).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{resp}");
    assert_eq!(status_of(&e, &id).0, "pending");
    // A code for another approval does not decide this one.
    let (_other, other_code) = approval(&e, "s2", "shell_exec: echo other", "low", 10);
    let (st, resp) = decide(&e, &tok, &id, json!({ "payload_hash": h, "code": other_code, "decision": "approved" })).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert_eq!(status_of(&e, &id).0, "pending");
    // Missing code: refused by the parser, nothing decided.
    let (st, _) = decide(&e, &tok, &id, json!({ "payload_hash": h, "decision": "approved" })).await;
    assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(status_of(&e, &id).0, "pending");
}

/// Guard: decided_by comes from the token, never the body.
#[tokio::test]
async fn decided_by_is_the_phone_label() {
    let e = env();
    let (tok, dev_id) = phone(&e, BOTH).await;
    let (id, code) = approval(&e, "s1", "shell_exec: echo hi", "low", 10);
    let h = hash_in(&list(&e, &tok).await, &id);
    let (st, resp) = decide(
        &e,
        &tok,
        &id,
        json!({ "payload_hash": h, "code": code, "decision": "approved", "decided_by": "owner", "approver": "owner" }),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    let want = format!("phone:{}", &dev_id[..8]);
    assert_eq!(status_of(&e, &id), ("approved".to_string(), Some(want.clone())));
    assert_eq!(j(&resp)["approval"]["decided_by"], want.as_str());
}

#[tokio::test]
async fn expired_approval_is_refused() {
    let e = env();
    let (tok, _) = phone(&e, BOTH).await;
    let (id, code) = approval(&e, "s1", "shell_exec: echo hi", "low", 10);
    let h = hash_in(&list(&e, &tok).await, &id);
    // Expire it after the phone saw it. The keyed hash covers expires_at,
    // so recompute what the inbox would show for the new expiry.
    let past = (Utc::now() - Duration::minutes(1)).to_rfc3339();
    e.state
        .db
        .with_conn(|c| {
            c.execute("UPDATE approvals SET expires_at = ?1 WHERE id = ?2", params![past, id])?;
            Ok(())
        })
        .unwrap();
    let snap = e.state.inbox.snapshot(&e.state.db);
    let h2 = snap.needs_you.iter().find(|c| c.id == id).unwrap().payload_hash.clone();
    assert_ne!(h, h2);
    assert!(list(&e, &tok).await.is_empty());
    let (st, resp) = decide(&e, &tok, &id, json!({ "payload_hash": h2, "code": code, "decision": "approved" })).await;
    assert_eq!(st, StatusCode::GONE, "{resp}");
    assert_ne!(status_of(&e, &id).0, "approved");
}

#[tokio::test]
async fn concurrent_decides_have_one_winner() {
    let e = env();
    let (tok, _) = phone(&e, BOTH).await;
    let (id, code) = approval(&e, "s1", "shell_exec: echo hi", "low", 10);
    let h = hash_in(&list(&e, &tok).await, &id);
    let body = json!({ "payload_hash": h, "code": code, "decision": "approved" });
    let futs: Vec<_> = (0..8).map(|_| decide(&e, &tok, &id, body.clone())).collect();
    let results = futures_util::future::join_all(futs).await;
    let ok = results.iter().filter(|(s, _)| *s == StatusCode::OK).count();
    assert_eq!(ok, 1, "{results:?}");
    assert_eq!(status_of(&e, &id).0, "approved");
}

/// OpenSpec change approvals: shown as "approve on this computer", refused
/// cleanly by code from the phone; denying still works.
#[tokio::test]
async fn openspec_approvals_are_approved_only_on_this_computer() {
    let e = env();
    let (tok, _) = phone(&e, BOTH).await;
    let (id, code) = approval(&e, "s1", "openspec: add-auth", crate::workspace_collab::openspec::OPENSPEC_RISK, 10);
    let cards = list(&e, &tok).await;
    let card = cards.iter().find(|c| c["id"] == id.as_str()).unwrap();
    assert_eq!(card["can_approve_here"], false);
    assert!(card["note"].as_str().unwrap().contains("on this computer"));
    let h = hash_in(&cards, &id);
    let before = failures(&e);
    let (st, resp) = decide(&e, &tok, &id, json!({ "payload_hash": h, "code": code, "decision": "approved" })).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert_eq!(status_of(&e, &id).0, "pending");
    assert_eq!(failures(&e), before);
    let (st, resp) = decide(&e, &tok, &id, json!({ "payload_hash": h, "code": code, "decision": "denied" })).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert_eq!(status_of(&e, &id).0, "denied");
}

/// Lanes: every waiting card once, expired ones not at all, and a chat with
/// something waiting is not also listed as Working or Idle.
#[tokio::test]
async fn lanes_count_each_item_once() {
    let e = env();
    let db = &e.state.db;
    let busy = db.create_session("Busy", "local_only", "local-echo", "local_builtin", "Auto", "Simple", "native").unwrap();
    let blocked = db.create_session("Blocked", "local_only", "local-echo", "local_builtin", "Auto", "Simple", "native").unwrap();
    let idle = db.create_session("Idle", "local_only", "local-echo", "local_builtin", "Auto", "Simple", "native").unwrap();
    db.update_session_status(&busy.id, "running").unwrap();
    db.update_session_status(&blocked.id, "running").unwrap();
    approval(&e, &blocked.id, "shell_exec: echo a", "low", 10);
    approval(&e, &blocked.id, "shell_exec: echo old", "low", -5);
    e.state
        .inbox
        .create_card(&blocked.id, crate::inbox::InboxCardKind::Question, "Q", "q", None, 15, &e.state.vault)
        .unwrap();

    let (st, body) = call(&e.app, "GET", "/api/inbox/lanes", Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let lanes = j(&body)["lanes"].as_array().unwrap().clone();
    let lane = |k: &str| lanes.iter().find(|l| l["key"] == k).unwrap().clone();
    assert_eq!(lane("waiting")["label"], "Waiting for you");
    assert_eq!(lane("waiting")["count"], 2, "{body}");
    assert_eq!(lane("working")["count"], 1, "{body}");
    assert_eq!(lane("working")["items"][0]["session_id"], busy.id.as_str());
    assert_eq!(lane("idle")["count"], 1, "{body}");
    assert_eq!(lane("idle")["items"][0]["session_id"], idle.id.as_str());
    let ids: Vec<&str> = lanes
        .iter()
        .flat_map(|l| l["items"].as_array().unwrap().iter().map(|i| i["id"].as_str().unwrap()))
        .collect();
    let unique: HashSet<&str> = ids.iter().copied().collect();
    assert_eq!(ids.len(), unique.len(), "{body}");
    // Lanes never carry approval codes.
    for a in db.list_approvals().unwrap() {
        assert!(!body.contains(a["code"].as_str().unwrap()), "{body}");
    }
}

#[test]
fn templates_match_one_segment() {
    use crate::principal::path_matches_template as m;
    assert!(m("/api/phone/approvals/{id}/decide", "/api/phone/approvals/abc/decide"));
    assert!(!m("/api/phone/approvals/{id}/decide", "/api/phone/approvals//decide"));
    assert!(!m("/api/phone/approvals/{id}/decide", "/api/phone/approvals/a/b/decide"));
    assert!(!m("/api/phone/approvals/{id}/decide", "/api/phone/approvals/a/decide/"));
    assert!(!m("/api/phone/approvals", "/api/phone/approvals/"));
    assert!(m("/api/health", "/api/health"));
}

/// Approve from the phone, expecting the "approve on this computer" refusal
/// before the code is tried; then deny, which works.
async fn approve_refused_then_deny(e: &Env, tok: &str, id: &str, code: &str) {
    let cards = list(e, tok).await;
    let card = cards.iter().find(|c| c["id"] == id).unwrap().clone();
    assert_eq!(card["can_approve_here"], false, "{card}");
    assert!(card["note"].as_str().unwrap().contains("on this computer"), "{card}");
    let h = card["payload_hash"].as_str().unwrap().to_string();
    let before = failures(e);
    let (st, resp) = decide(e, tok, id, json!({ "payload_hash": h, "code": code, "decision": "approved" })).await;
    assert_eq!(st, StatusCode::CONFLICT, "{resp}");
    assert!(resp.contains("on this computer"), "{resp}");
    assert_eq!(status_of(e, id).0, "pending");
    assert_eq!(failures(e), before, "the refusal counted as a wrong code");
    let (st, resp) = decide(e, tok, id, json!({ "payload_hash": h, "code": code, "decision": "denied" })).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
    assert_eq!(status_of(e, id).0, "denied");
}

/// Guard: a command longer than the phone shows cannot be approved there.
/// `echo <padding>; <harmful>` would otherwise show only the harmless start.
#[tokio::test]
async fn long_command_is_approved_only_on_this_computer() {
    let e = env();
    let (tok, _) = phone(&e, BOTH).await;
    let summary = format!("shell_exec: echo {}; rm -rf ~/projects", "a".repeat(PHONE_SUMMARY_MAX_CHARS));
    let (id, code) = approval(&e, "s1", &summary, "low", 10);
    let cards = list(&e, &tok).await;
    let shown = cards.iter().find(|c| c["id"] == id.as_str()).unwrap()["summary"].as_str().unwrap().to_string();
    assert!(!shown.contains("rm -rf"), "{shown}");
    approve_refused_then_deny(&e, &tok, &id, &code).await;

    // Exactly at the limit is shown whole and stays approvable.
    let at_limit = "b".repeat(PHONE_SUMMARY_MAX_CHARS);
    assert_eq!(phone_text(&at_limit), (at_limit.clone(), true));
    assert!(!phone_text(&format!("{at_limit}c")).1);
    let (id2, code2) = approval(&e, "s1", &at_limit, "low", 10);
    let h2 = hash_in(&list(&e, &tok).await, &id2);
    let (st, resp) = decide(&e, &tok, &id2, json!({ "payload_hash": h2, "code": code2, "decision": "approved" })).await;
    assert_eq!(st, StatusCode::OK, "{resp}");
}

/// Guard: a summary the phone shows redacted cannot be approved there.
#[tokio::test]
async fn redacted_summary_is_approved_only_on_this_computer() {
    let e = env();
    let (tok, _) = phone(&e, BOTH).await;
    // Stored before the value is known to be secret, so the stored summary
    // holds it and the phone's redaction changes the text.
    let secret = format!("phoneSecretValue{}", uuid::Uuid::new_v4().simple());
    let (id, code) = approval(&e, "s1", &format!("shell_exec: curl -H 'k: {secret}' https://example.org"), "low", 10);
    crate::sandbox::register_secret_value(&secret);
    let cards = list(&e, &tok).await;
    let shown = cards.iter().find(|c| c["id"] == id.as_str()).unwrap()["summary"].as_str().unwrap().to_string();
    assert!(!shown.contains(&secret) && shown.contains("[REDACTED"), "{shown}");
    approve_refused_then_deny(&e, &tok, &id, &code).await;
}

/// Guard: characters that hide or reorder text (newlines, bidi overrides
/// and isolates, zero-width, tags) make a summary not approvable from the
/// phone, and are never sent to it as they are.
#[tokio::test]
async fn hidden_characters_are_approved_only_on_this_computer() {
    let e = env();
    let (tok, _) = phone(&e, BOTH).await;
    for c in ['\n', '\r', '\t', '\u{1b}', '\u{202E}', '\u{2066}', '\u{200B}', '\u{200F}', '\u{2028}', '\u{FEFF}', '\u{E0041}'] {
        let (id, code) = approval(&e, "s1", &format!("shell_exec: echo hi{c}rm -rf ~"), "low", 10);
        let cards = list(&e, &tok).await;
        let shown = cards.iter().find(|x| x["id"] == id.as_str()).unwrap()["summary"].as_str().unwrap().to_string();
        assert!(!shown.contains(c), "U+{:04X} sent to the phone: {shown:?}", c as u32);
        approve_refused_then_deny(&e, &tok, &id, &code).await;
    }
}
