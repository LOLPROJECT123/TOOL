//! Egress credential proxy through the real router (auth middleware, #99
//! tokens, the approvals route). Outside hosts are never contacted: the
//! upstreams are loopback servers and host names go through an injected
//! resolver. The PR description lists the mutation run for each guard.

use super::*;
use axum::body::Body;
use axum::http::Request;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

const ROOT: &str = "rootSENTINELegresstoken0123456789abcdef";
/// Fake key, never a real credential. Has characters that base64 and
/// percent-encoding change.
const SECRET: &str = "egr+TEST/key=0123456789&abc";
const GATEWAY_PORT: u16 = 7700;

struct Env {
    data_dir: std::path::PathBuf,
    db: Database,
    vault: crate::providers::SecretVault,
    app: Router,
    _dir: tempfile::TempDir,
}

fn state_for(data_dir: &std::path::Path) -> crate::api::AppState {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data_dir.to_path_buf();
    cfg.db_path = data_dir.join("harness.db");
    cfg.auth_token = ROOT.into();
    cfg.port = GATEWAY_PORT;
    crate::api::AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        // Memory only: tests never touch the OS keychain.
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
    }
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    std::fs::write(data_dir.join("auth-token"), format!("{}\n", ROOT)).unwrap();
    std::fs::create_dir_all(data_dir.join("workspace")).unwrap();
    let state = state_for(&data_dir);
    let db = state.db.clone();
    let vault = state.vault.clone();
    Env { _dir: dir, data_dir, db, vault, app: crate::api::build_router(state) }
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

fn session(db: &Database, class: &str) -> String {
    db.create_session("egress", class, "m", "ollama", "balanced", "plain", "native").unwrap().id
}

async fn agent(app: &Router, agent_id: &str, session: &str, caps: &[&str]) -> String {
    let (st, body) = call(
        app,
        "POST",
        "/api/principals/agents",
        Some(ROOT),
        Some(json!({ "agent_id": agent_id, "session_id": session, "caps": caps })),
    )
    .await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    j(&body)["token"].as_str().unwrap().to_string()
}

fn entry(host: &str) -> EgressManifestEntry {
    EgressManifestEntry {
        id: "api".into(),
        host: host.into(),
        allowed_methods: vec!["GET".into(), "POST".into()],
        allowed_path_prefixes: vec!["/v1".into()],
        inject_header_name: "Authorization".into(),
        inject_header_prefix: "Bearer ".into(),
        vault_secret_ref: "egress:demo".into(),
        allowed_agents: vec!["alpha".into()],
    }
}

/// Owner: request, read the code from the approvals list, approve.
/// Returns the approval id.
async fn approve(app: &Router, e: &EgressManifestEntry) -> String {
    let (st, body) = call(app, "POST", "/api/egress/manifest/request", Some(ROOT), Some(json!({ "entry": e }))).await;
    assert_eq!(st, StatusCode::CREATED, "{body}");
    let id = j(&body)["approval"]["id"].as_str().unwrap().to_string();
    let (_, list) = call(app, "GET", "/api/approvals", Some(ROOT), None).await;
    let row = j(&list).as_array().unwrap().iter().find(|a| a["id"] == id.as_str()).unwrap().clone();
    assert_eq!(row["requested_by"], "owner", "server-derived requester: {row}");
    let code = row["code"].as_str().unwrap().to_string();
    assert!(!body.contains(&code), "the requester must never get the code");
    let (st, b) = call(app, "POST", &format!("/api/approvals/{}/decide", code), Some(ROOT), Some(json!({ "decision": "approved" }))).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    id
}

async fn register_via_router(app: &Router, e: &EgressManifestEntry) {
    let id = approve(app, e).await;
    let (st, body) = call(app, "POST", "/api/egress/manifest", Some(ROOT), Some(json!({ "entry": e, "approval_id": id }))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
}

// --- loopback upstreams -----------------------------------------------------

type Seen = Arc<Mutex<Vec<String>>>;

thread_local! {
    /// The "are you a model engine" questions the quiet stand-ins got. Tests
    /// run on one thread each.
    static QUESTIONS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// The questions were asked, and carried no key and no body.
fn assert_questions_bare() {
    QUESTIONS.with(|q| {
        let q = q.borrow();
        assert!(!q.is_empty(), "no question was asked");
        for r in q.iter() {
            assert!(!r.to_ascii_lowercase().contains("authorization") && !r.contains(SECRET), "{r}");
            assert!(r.ends_with("\r\n\r\n"), "a body was sent: {r}");
        }
    });
}

/// Loopback service that is not a model engine: the question every loopback
/// server is asked gets a 404 and is kept in its own list. Records every other
/// request,
/// answers with `respond`.
async fn server(respond: impl Fn(&str) -> String + Send + Sync + 'static) -> (SocketAddr, Seen) {
    stand_in(false, respond).await
}

async fn stand_in(counts_questions: bool, respond: impl Fn(&str) -> String + Send + Sync + 'static) -> (SocketAddr, Seen) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let respond = Arc::new(respond);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { return };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            loop {
                let n = match sock.read(&mut tmp).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                buf.extend_from_slice(&tmp[..n]);
                let text = String::from_utf8_lossy(&buf).to_string();
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&buf).to_string();
            if !counts_questions && text.starts_with("GET /api/version ") {
                QUESTIONS.with(|q| q.borrow_mut().push(text.clone()));
                let not_found = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = sock.write_all(not_found.as_bytes()).await;
                let _ = sock.shutdown().await;
                continue;
            }
            s2.lock().unwrap().push(text.clone());
            let resp = respond(&text);
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
        }
    });
    (addr, seen)
}

fn http_ok(body: &str, extra_headers: &str) -> String {
    format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n{}Content-Length: {}\r\nConnection: close\r\n\r\n{}", extra_headers, body.len(), body)
}

struct FakeResolver {
    answers: Vec<IpAddr>,
    calls: AtomicUsize,
}

impl net::Resolve for FakeResolver {
    fn lookup(&self, _host: &str, _port: u16) -> std::io::Result<Vec<IpAddr>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.answers.clone())
    }
}

fn install_resolver(answers: &[&str]) -> Arc<FakeResolver> {
    let r = Arc::new(FakeResolver { answers: answers.iter().map(|a| a.parse().unwrap()).collect(), calls: AtomicUsize::new(0) });
    let dynr: Arc<dyn net::Resolve> = r.clone();
    net::TEST_RESOLVER.with(|t| *t.borrow_mut() = Some(dynr));
    r
}

async fn proxy_call(app: &Router, token: &str, session: &str, method: &str, url: &str, body: Option<&str>) -> (StatusCode, String) {
    let mut b = json!({ "session_id": session, "manifest_id": "api", "method": method, "url": url });
    if let Some(x) = body {
        b["body"] = json!(x);
        b["content_type"] = json!("text/plain");
    }
    call(app, "POST", "/api/egress/proxy", Some(token), Some(b)).await
}

// --- tests -------------------------------------------------------------------

/// Guards: middleware allowlist + `Cap::EgressProxy` + allowed_agents.
#[tokio::test]
async fn agents_cannot_reach_owner_routes_or_proxy_without_cap_or_listing() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let all = &["tools.call", "inbox.cards", "memory.propose", "devices", "egress.proxy"];
    let tok = agent(&e.app, "alpha", &sid, all).await;
    let x = entry("127.0.0.1:9");
    for (m, uri, body) in [
        ("GET", "/api/egress/manifest", None),
        ("POST", "/api/egress/manifest/request", Some(json!({ "entry": x }))),
        ("POST", "/api/egress/manifest", Some(json!({ "entry": x, "approval_id": "x" }))),
        ("DELETE", "/api/egress/manifest/api", None),
        ("POST", "/api/egress/handoff", Some(json!({ "repo_path": ".", "trusted_base_sha": "a", "head_sha": "b" }))),
        ("GET", "/api/approvals", None),
    ] {
        let (st, b) = call(&e.app, m, uri, Some(&tok), body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}: {b}");
    }

    let (addr, seen) = server(|_| http_ok("ok", "")).await;
    register_via_router(&e.app, &entry(&addr.to_string())).await;
    e.vault.set_key("egress:demo", SECRET.into());
    let url = format!("http://{}/v1/x", addr);

    let no_cap = agent(&e.app, "alpha", &sid, &["tools.call"]).await;
    let (st, _) = proxy_call(&e.app, &no_cap, &sid, "GET", &url, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "no egress.proxy cap");
    let unlisted = agent(&e.app, "beta", &sid, &["egress.proxy"]).await;
    let (st, b) = proxy_call(&e.app, &unlisted, &sid, "GET", &url, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "agent not in allowed_agents: {b}");
    // Another chat's session id is refused by the middleware.
    let other = session(&e.db, "api_ok");
    let (st, _) = proxy_call(&e.app, &tok, &other, "GET", &url, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    // The old body field is gone.
    let (st, _) = call(&e.app, "POST", "/api/egress/proxy", Some(&tok), Some(json!({ "manifest_id": "api", "mcp_scope": "x", "method": "GET", "url": url }))).await;
    assert!(st.is_client_error());
    assert!(seen.lock().unwrap().is_empty(), "nothing reached the upstream");

    let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &url, None).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_questions_bare();
}

/// Guard: `OwnerOnly` on the handlers (without the middleware).
#[tokio::test]
async fn owner_only_handlers_refuse_agents_without_the_middleware() {
    let e = env();
    let state = state_for(&e.data_dir);
    let as_agent = Principal::Agent(crate::principal::AgentPrincipal {
        id: "p".into(),
        agent_id: "alpha".into(),
        session_id: "s".into(),
        caps: vec![Cap::EgressProxy],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    let bare: Router = Router::new().nest("/api", routes()).with_state(state);
    let x = entry("127.0.0.1:9");
    for (m, uri, body) in [
        ("GET", "/api/egress/manifest", String::new()),
        ("POST", "/api/egress/manifest/request", json!({ "entry": x }).to_string()),
        ("POST", "/api/egress/manifest", json!({ "entry": x, "approval_id": "x" }).to_string()),
        ("DELETE", "/api/egress/manifest/api", String::new()),
        ("POST", "/api/egress/handoff", json!({ "repo_path": ".", "trusted_base_sha": "a", "head_sha": "b" }).to_string()),
    ] {
        let mut req = Request::builder().method(m).uri(uri).header("content-type", "application/json").body(Body::from(body)).unwrap();
        req.extensions_mut().insert(as_agent.clone());
        let st = bare.clone().oneshot(req).await.unwrap().status();
        assert_eq!(st, StatusCode::FORBIDDEN, "{m} {uri}");
    }
    assert!(e.db.list_approvals().unwrap().is_empty(), "no approval was opened");
}

/// Guards: approval by id only, bound to the hash of every field, single use.
#[tokio::test]
async fn register_needs_an_approved_unused_approval_for_exactly_this_entry() {
    let e = env();
    let base = entry("127.0.0.1:9");
    let (st, body) = call(&e.app, "POST", "/api/egress/manifest/request", Some(ROOT), Some(json!({ "entry": base }))).await;
    assert_eq!(st, StatusCode::CREATED);
    let v = j(&body);
    let id = v["approval"]["id"].as_str().unwrap().to_string();
    assert!(v["approval"].get("code").is_none());
    let code = e.db.list_approvals().unwrap()[0]["code"].as_str().unwrap().to_string();
    assert!(!body.contains(&code));
    // The summary shows every field.
    let summary = v["approval"]["action_summary"].as_str().unwrap();
    for part in ["'api'", "egress:demo", "Authorization", "\"Bearer \"", "GET, POST", "127.0.0.1:9", "/v1", "alpha"] {
        assert!(summary.contains(part), "summary lacks {part}: {summary}");
    }

    let reg = |entry: &EgressManifestEntry, id: &str| json!({ "entry": entry, "approval_id": id });
    let (st, _) = call(&e.app, "POST", "/api/egress/manifest", Some(ROOT), Some(reg(&base, &id))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "pending approval must not register");

    let (st, _) = call(&e.app, "POST", &format!("/api/approvals/{}/decide", code), Some(ROOT), Some(json!({ "decision": "approved" }))).await;
    assert_eq!(st, StatusCode::OK);

    let mut variants: Vec<EgressManifestEntry> = Vec::new();
    let mut v1 = base.clone(); v1.id = "api2".into(); variants.push(v1);
    let mut v2 = base.clone(); v2.host = "127.0.0.1:10".into(); variants.push(v2);
    let mut v3 = base.clone(); v3.allowed_methods = vec!["GET".into(), "POST".into(), "DELETE".into()]; variants.push(v3);
    let mut v4 = base.clone(); v4.allowed_path_prefixes = vec!["/".into()]; variants.push(v4);
    let mut v5 = base.clone(); v5.inject_header_name = "X-Api-Key".into(); variants.push(v5);
    let mut v6 = base.clone(); v6.inject_header_prefix = "Token ".into(); variants.push(v6);
    let mut v7 = base.clone(); v7.vault_secret_ref = "egress:other".into(); variants.push(v7);
    let mut v8 = base.clone(); v8.allowed_agents = vec!["alpha".into(), "mallory".into()]; variants.push(v8);
    for (i, changed) in variants.iter().enumerate() {
        let (st, b) = call(&e.app, "POST", "/api/egress/manifest", Some(ROOT), Some(reg(changed, &id))).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "variant {i} must not register: {b}");
    }
    assert!(load(&e.db).unwrap().is_empty());

    let (st, b) = call(&e.app, "POST", "/api/egress/manifest", Some(ROOT), Some(reg(&base, &id))).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let (st, _) = call(&e.app, "POST", "/api/egress/manifest", Some(ROOT), Some(reg(&base, &id))).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "approval reused");

    // The code path is gone: a code in the body is an unknown field.
    let (st, _) = call(&e.app, "POST", "/api/egress/manifest", Some(ROOT), Some(json!({ "entry": base, "approval_code": code, "approver": "owner" }))).await;
    assert!(st.is_client_error());

    let (st, b) = call(&e.app, "GET", "/api/egress/manifest", Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(j(&b)["entries"].as_array().unwrap().len(), 1);
    let (st, _) = call(&e.app, "DELETE", "/api/egress/manifest/api", Some(ROOT), None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(load(&e.db).unwrap().is_empty());
}

/// Guards: entry validation (egress: prefix, header, prefixes, host, methods).
#[test]
fn entry_validation() {
    let ok = entry("api.example.test");
    assert!(validate_entry(&ok, GATEWAY_PORT).is_ok());
    let mut cases: Vec<(&str, EgressManifestEntry)> = Vec::new();
    for r in ["claude", "openai", "egress:", "EGRESS:x", "egress:Upper", "egress:a/b"] {
        let mut x = ok.clone(); x.vault_secret_ref = r.into(); cases.push(("secret ref", x));
    }
    for h in ["Host", "content-length", "Transfer-Encoding", "Connection", "TE", "Upgrade", "Proxy-Authorization", "bad header", ""] {
        let mut x = ok.clone(); x.inject_header_name = h.into(); cases.push(("header", x));
    }
    for p in ["v1", "/v1/%2e%2e", "/v1/../admin", "/v1/./x", "/v1\\x", "/v1?x", "/v1#x", "/v 1"] {
        let mut x = ok.clone(); x.allowed_path_prefixes = vec![p.into()]; cases.push(("prefix", x));
    }
    let mut x = ok.clone(); x.allowed_path_prefixes.clear(); cases.push(("no prefix", x));
    for h in ["API.example.test", "api.example.test/x", "user@api.example.test", "https://api.example.test", "api.example.test:443:1", "127.0.0.1:7700", ""] {
        let mut x = ok.clone(); x.host = h.into(); cases.push(("host", x));
    }
    for m in [vec![], vec!["get".to_string()], vec!["TRACE".to_string()], vec!["GET".to_string(), "GET".to_string()]] {
        let mut x = ok.clone(); x.allowed_methods = m; cases.push(("methods", x));
    }
    let mut x = ok.clone(); x.allowed_agents.clear(); cases.push(("agents", x));
    let mut x = ok.clone(); x.id = "Bad Id".into(); cases.push(("id", x));
    for (what, c) in cases {
        assert!(validate_entry(&c, GATEWAY_PORT).is_err(), "{what} must be refused: {c:?}");
    }
    // Every field changes the hash.
    let h = manifest_hash(&ok);
    let mut y = ok.clone(); y.allowed_agents.push("b".into());
    assert_ne!(manifest_hash(&y), h);
}

/// Guards: injection, scrubbing of every form, no response headers, audit
/// rows without the key, DB never holds the key, manifest survives reopen.
#[tokio::test]
async fn proxy_injects_scrubs_and_persists_without_the_key() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let tok = agent(&e.app, "alpha", &sid, &["egress.proxy"]).await;
    let forms = net::secret_forms(SECRET, &format!("Bearer {}", SECRET));
    let echo_body = format!("raw={} | forms={}", SECRET, forms.join(" | "));
    let echo_body2 = echo_body.clone();
    let (addr, seen) = server(move |_| http_ok(&echo_body2, &format!("X-Echo: {}\r\n", SECRET))).await;
    register_via_router(&e.app, &entry(&addr.to_string())).await;
    e.vault.set_key("egress:demo", SECRET.into());

    let (st, b) = proxy_call(&e.app, &tok, &sid, "POST", &format!("http://{}/v1/items?page=2", addr), Some("hello")).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    let req_text = seen.lock().unwrap()[0].clone();
    assert!(req_text.starts_with("POST /v1/items?page=2 HTTP/1.1"), "{req_text}");
    assert!(req_text.contains(&format!("authorization: Bearer {}", SECRET)), "{req_text}");
    for f in &forms {
        assert!(!b.contains(f.as_str()), "response leaks a form of the key: {f}");
    }
    assert!(!b.contains("X-Echo") && !b.contains("x-echo"), "no response headers returned");
    let v = j(&b);
    assert_eq!(v["status"], 200);
    assert!(v["key_copies_removed"].as_u64().unwrap() >= forms.len() as u64);

    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains(AUDIT_TOOL) && audit.contains("allowed"));
    assert!(!audit.contains(SECRET) && !audit.contains("hello"));
    let egress = serde_json::to_string(&e.db.list_egress_log().unwrap()).unwrap();
    assert!(egress.contains("127.0.0.1"));

    // The database files never hold the key.
    for f in std::fs::read_dir(&e.data_dir).unwrap().flatten() {
        let name = f.file_name().to_string_lossy().to_string();
        if name.starts_with("harness.db") {
            let bytes = std::fs::read(f.path()).unwrap();
            assert!(!bytes.windows(SECRET.len()).any(|w| w == SECRET.as_bytes()), "{name} holds the key");
        }
    }
    // Survives reopening the database.
    let reopened = Database::open(&e.data_dir.join("harness.db")).unwrap();
    assert_eq!(load(&reopened).unwrap(), vec![entry(&addr.to_string())]);
    assert_questions_bare();
}

/// Guard: scrub-then-trim at the 1 MiB cap. One key ends just before the
/// cut (trimming first would leave its start), one straddles the cut.
#[tokio::test]
async fn keys_near_or_across_the_response_cap_never_leak() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let tok = agent(&e.app, "alpha", &sid, &["egress.proxy"]).await;
    let cap = net::MAX_RESPONSE_BYTES;
    // The trim length is the longest form of the key. "near": the key
    // sits across the trim point (inside the capped bytes), so trimming
    // before scrubbing would leave its first 17 characters.
    let longest = net::secret_forms(SECRET, &format!("Bearer {}", SECRET)).iter().map(|f| f.len()).max().unwrap();
    let (addr, _) = server(move |req| {
        let before = if req.starts_with("GET /v1/near") { cap - longest - 17 } else { cap - 10 };
        let body = format!("{}{}{}", "a".repeat(before), SECRET, "b".repeat(4096));
        http_ok(&body, "")
    })
    .await;
    register_via_router(&e.app, &entry(&addr.to_string())).await;
    e.vault.set_key("egress:demo", SECRET.into());
    for path in ["/v1/near", "/v1/across"] {
        let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &format!("http://{}{}", addr, path), None).await;
        assert_eq!(st, StatusCode::OK, "{path}");
        let v = j(&b);
        assert_eq!(v["body_truncated"], true, "{path}");
        let body = v["body"].as_str().unwrap();
        assert!(!body.contains(&SECRET[..8]), "{path}: part of the key was returned");
        assert!(body.len() > cap - 200, "{path}: body kept");
    }
}

/// Guards: '/' boundary, raw-path checks.
#[tokio::test]
async fn paths_must_match_at_a_segment_boundary_and_stay_plain() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let tok = agent(&e.app, "alpha", &sid, &["egress.proxy"]).await;
    let (addr, seen) = server(|_| http_ok("ok", "")).await;
    register_via_router(&e.app, &entry(&addr.to_string())).await;
    e.vault.set_key("egress:demo", SECRET.into());
    for path in [
        "/v1evil",
        "/v1evil/x",
        "/v2/x",
        "/v1/%252e%252e/admin",
        "/v1/%2e%2e/admin",
        "/v1/../admin",
        "/v1/./x",
        "/v1%2fx",
    ] {
        let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &format!("http://{}{}", addr, path), None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{path}: {b}");
    }
    for url in [
        format!("http://user:pw@{}/v1/x", addr),
        format!("http://{}/v1/x#frag", addr),
        format!("http://{}/v1\\x", addr),
        format!("http://{}/v1/x", addr).replace("127.0.0.1", "localhost"),
    ] {
        let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &url, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{url}: {b}");
    }
    let (st, _) = proxy_call(&e.app, &tok, &sid, "DELETE", &format!("http://{}/v1/x", addr), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "method not in the entry");
    assert!(seen.lock().unwrap().is_empty());
    for path in ["/v1", "/v1/", "/v1/x/y"] {
        let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &format!("http://{}{}", addr, path), None).await;
        assert_eq!(st, StatusCode::OK, "{path}: {b}");
    }
}

/// Guards: IP check (resolved and literal), one lookup only, https rule.
#[tokio::test]
async fn private_addresses_and_rebinding_are_refused_before_the_key() {
    let e = env();
    if crate::privacy::env_lock_on() {
        return; // Local Only refuses these first; covered by the Local Only test.
    }
    let sid = session(&e.db, "api_ok");
    let tok = agent(&e.app, "alpha", &sid, &["egress.proxy"]).await;
    // No key is stored, so even with a broken check nothing could be sent
    // anywhere; the order (address check before key) is tested below with
    // `proxy` directly.
    register_via_router(&e.app, &entry("api.example.test")).await;
    let url = "https://api.example.test/v1/x";
    for answers in [
        vec!["10.0.0.5"],
        vec!["127.0.0.1"],
        vec!["169.254.169.254"],
        vec!["100.100.100.200"],
        vec!["::ffff:127.0.0.1"],
        vec!["fd00:ec2::254"],
        vec!["0.0.0.0"],
        // Rebinding: one public answer and one internal one.
        vec!["93.184.216.34", "192.168.1.10"],
    ] {
        let r = install_resolver(&answers);
        let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", url, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{answers:?}: {b}");
        assert!(b.contains("private, local or reserved"), "{answers:?}: {b}");
        assert_eq!(r.calls.load(Ordering::SeqCst), 1, "looked up exactly once");
    }
    // Plain http to a remote host is refused before any lookup.
    let r = install_resolver(&["93.184.216.34"]);
    let (st, _) = proxy_call(&e.app, &tok, &sid, "GET", "http://api.example.test/v1/x", None).await;
    assert_eq!(st, StatusCode::FORBIDDEN);
    assert_eq!(r.calls.load(Ordering::SeqCst), 0);

    // Literal internal addresses in the manifest host.
    for host in ["10.1.2.3", "169.254.169.254", "[fd00:ec2::254]"] {
        let mut x = entry(host);
        x.id = "api".into();
        register_via_router(&e.app, &x).await;
        let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &format!("https://{}/v1/x", host), None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{host}: {b}");
        assert!(b.contains("private, local or reserved") || b.contains("metadata"), "{host}: {b}");
    }
    net::TEST_RESOLVER.with(|t| *t.borrow_mut() = None);

    // Order: the address is refused before the key is read.
    register_via_router(&e.app, &entry("api.example.test")).await;
    let reads = AtomicUsize::new(0);
    let secret = |_: &str| {
        reads.fetch_add(1, Ordering::SeqCst);
        None
    };
    let r = FakeResolver { answers: vec!["192.168.1.10".parse().unwrap()], calls: AtomicUsize::new(0) };
    let penv = ProxyEnv { db: &e.db, gateway_port: GATEWAY_PORT, resolver: &r, secret: &secret };
    let who = Principal::Owner(crate::principal::OwnerPrincipal { session_id: None });
    let req = EgressProxyRequest { session_id: sid.clone(), manifest_id: "api".into(), method: "GET".into(), url: url.into(), body: None, content_type: None };
    let res = proxy(&penv, &who, &req).await;
    assert!(res.is_err());
    assert_eq!(reads.load(Ordering::SeqCst), 0, "key read before the address check");
}

/// Guard: redirects are not followed.
#[tokio::test]
async fn redirects_are_returned_not_followed() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let tok = agent(&e.app, "alpha", &sid, &["egress.proxy"]).await;
    let (steal, stolen) = server(|_| http_ok("got it", "")).await;
    let loc = format!("http://{}/steal", steal);
    let (addr, _) = server(move |_| format!("HTTP/1.1 302 Found\r\nLocation: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", loc)).await;
    register_via_router(&e.app, &entry(&addr.to_string())).await;
    e.vault.set_key("egress:demo", SECRET.into());
    let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &format!("http://{}/v1/x", addr), None).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(j(&b)["status"], 302);
    assert!(stolen.lock().unwrap().is_empty(), "the redirect target was called");
}

/// Guard: proxy settings in the environment are ignored.
#[tokio::test]
async fn proxy_environment_is_ignored() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let tok = agent(&e.app, "alpha", &sid, &["egress.proxy"]).await;
    let (target, hit) = server(|_| http_ok("direct", "")).await;
    let (fake_proxy, proxied) = server(|_| http_ok("via proxy", "")).await;
    register_via_router(&e.app, &entry(&target.to_string())).await;
    e.vault.set_key("egress:demo", SECRET.into());
    let vars = ["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"];
    let saved: Vec<_> = vars.iter().map(|k| std::env::var(k).ok()).collect();
    let no_proxy_saved = (std::env::var("NO_PROXY").ok(), std::env::var("no_proxy").ok());
    for k in vars {
        std::env::set_var(k, format!("http://{}", fake_proxy));
    }
    std::env::remove_var("NO_PROXY");
    std::env::remove_var("no_proxy");
    let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &format!("http://{}/v1/x", target), None).await;
    for (k, v) in vars.iter().zip(saved) {
        match v {
            Some(v) => std::env::set_var(k, v),
            None => std::env::remove_var(k),
        }
    }
    if let Some(v) = no_proxy_saved.0 { std::env::set_var("NO_PROXY", v) }
    if let Some(v) = no_proxy_saved.1 { std::env::set_var("no_proxy", v) }
    assert_eq!(st, StatusCode::OK, "{b}");
    assert!(proxied.lock().unwrap().is_empty(), "went through the proxy");
    assert_eq!(hit.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn linked_devices_and_my_own_computers_reach_this_computer_only() {
    let e = env();
    // No key stored and a private answer: with a broken check the request
    // still could not leave this computer.
    register_via_router(&e.app, &entry("api.example.test")).await;
    for class in ["fleet", "self_hosted"] {
        let chat = session(&e.db, class);
        let tok = agent(&e.app, "alpha", &chat, &["egress.proxy"]).await;
        let r = install_resolver(&["10.0.0.5"]);
        let (st, b) = proxy_call(&e.app, &tok, &chat, "GET", "https://api.example.test/v1/x", None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{class}: {b}");
        assert!(b.contains("This chat is set to “"), "{class}: {b}");
        assert_eq!(r.calls.load(Ordering::SeqCst), 0, "{class}: no lookup");
    }
    net::TEST_RESOLVER.with(|t| *t.borrow_mut() = None);

    e.vault.set_key("egress:demo", SECRET.into());
    let (addr, seen) = server(|_| http_ok("ok", "")).await;
    let mut here = entry(&addr.to_string());
    here.id = "api".into();
    register_via_router(&e.app, &here).await;
    let chat = session(&e.db, "self_hosted");
    let tok = agent(&e.app, "alpha", &chat, &["egress.proxy"]).await;
    let (st, b) = proxy_call(&e.app, &tok, &chat, "GET", &format!("http://{}/v1/x", addr), None).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert!(!seen.lock().unwrap().is_empty());
}

/// Guard: Local Only (session class and gateway lock) before lookup and key.
#[tokio::test]
async fn local_only_refuses_before_lookup_for_both_kinds() {
    let e = env();
    // No key stored and a private answer: with a broken gate the request
    // still could not leave this computer.
    register_via_router(&e.app, &entry("api.example.test")).await;
    let url = "https://api.example.test/v1/x";

    let lo = session(&e.db, "local_only");
    let tok = agent(&e.app, "alpha", &lo, &["egress.proxy"]).await;
    let r = install_resolver(&["10.0.0.5"]);
    let (st, b) = proxy_call(&e.app, &tok, &lo, "GET", url, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
    assert!(b.contains("Local Only"), "{b}");
    assert_eq!(r.calls.load(Ordering::SeqCst), 0, "session class: no lookup");

    let open = session(&e.db, "api_ok");
    let tok2 = agent(&e.app, "alpha", &open, &["egress.proxy"]).await;
    e.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    let (st, b) = proxy_call(&e.app, &tok2, &open, "GET", url, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
    assert!(b.contains("Local Only"), "{b}");
    assert_eq!(r.calls.load(Ordering::SeqCst), 0, "gateway lock: no lookup");
    let log = serde_json::to_string(&e.db.list_egress_log().unwrap()).unwrap();
    assert!(log.contains("Local Only is on"), "the refusal is in the egress log: {log}");
    // An agent cannot change a switch: it is told to ask, and not where one is.
    assert!(b.contains("Ask the owner") && !b.contains("Settings") && !b.contains("HARNESS_"), "{b}");

    // The log names the cause the answer names.
    e.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": false }), true).unwrap();
    let own = session(&e.db, "self_hosted");
    let tok3 = agent(&e.app, "alpha", &own, &["egress.proxy"]).await;
    let (st, b) = proxy_call(&e.app, &tok3, &own, "GET", url, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
    let log = serde_json::to_string(&e.db.list_egress_log().unwrap()).unwrap();
    assert!(b.contains("“My own computers”") && log.contains("“My own computers”"), "{b} / {log}");
    crate::privacy::TEST_ENV_LOCK.set(true);
    let (st, b) = proxy_call(&e.app, &tok3, &own, "GET", url, None).await;
    crate::privacy::TEST_ENV_LOCK.set(false);
    assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
    assert!(b.contains("Ask the owner") && !b.contains("HARNESS_"), "{b}");
    e.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    net::TEST_RESOLVER.with(|t| *t.borrow_mut() = None);

    // Loopback stays allowed under Local Only.
    e.vault.set_key("egress:demo", SECRET.into());
    let (addr, seen) = server(|_| http_ok("ok", "")).await;
    let mut lx = entry(&addr.to_string());
    lx.id = "api".into();
    register_via_router(&e.app, &lx).await;
    let (st, b) = proxy_call(&e.app, &tok2, &open, "GET", &format!("http://{}/v1/x", addr), None).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_questions_bare();
}

/// Outbound secrets, e-mail addresses and the canary are refused.
#[tokio::test]
async fn outbound_secrets_pii_and_canary_are_refused() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let tok = agent(&e.app, "alpha", &sid, &["egress.proxy"]).await;
    let (addr, seen) = server(|_| http_ok("ok", "")).await;
    register_via_router(&e.app, &entry(&addr.to_string())).await;
    e.vault.set_key("egress:demo", SECRET.into());
    let base = format!("http://{}/v1/x", addr);
    for (url, body) in [
        (base.clone(), Some("token sk-ant-api03-abcdefghijklmnopqrstuvwxyz")),
        (base.clone(), Some("{\"to\":\"alice@example.com\"}")),
        (base.clone(), Some(crate::egress::WORKSPACE_CANARY_TOKEN)),
        (format!("{}?k=ghp_abcdefghijklmnopqrstuvwxyz0123456789", base), None),
        (format!("{}?mail=bob@example.org", base), None),
    ] {
        let (st, b) = proxy_call(&e.app, &tok, &sid, "POST", &url, body).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{url} {body:?}: {b}");
    }
    assert!(seen.lock().unwrap().is_empty());
    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    assert!(audit.contains("denied") && !audit.contains("alice@example.com"));
}

/// Every stored row and the database files, as one searchable text.
fn persisted_text(e: &Env) -> String {
    let mut all = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    all.push_str(&serde_json::to_string(&e.db.list_egress_log().unwrap()).unwrap());
    for f in std::fs::read_dir(&e.data_dir).unwrap().flatten() {
        if f.file_name().to_string_lossy().starts_with("harness.db") {
            all.push_str(&String::from_utf8_lossy(&std::fs::read(f.path()).unwrap()));
        }
    }
    all
}

/// Guards: the URL path is scanned; the query is scanned raw and after
/// each percent-decoding layer; more than `MAX_DECODE_ROUNDS` layers is
/// refused; the refused value is in no response, audit row, egress row or
/// database file, and the upstream gets nothing. An unknown manifest id is
/// not written to the audit log either.
#[tokio::test]
async fn url_path_and_encoded_query_are_scanned_and_never_persisted() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let tok = agent(&e.app, "alpha", &sid, &["egress.proxy"]).await;
    let (addr, seen) = server(|_| http_ok("ok", "")).await;
    register_via_router(&e.app, &entry(&addr.to_string())).await;
    e.vault.set_key("egress:demo", SECRET.into());
    let base = format!("http://{}", addr);
    let canary = crate::egress::WORKSPACE_CANARY_TOKEN;
    // (url suffix, marker that must never be stored or returned)
    let cases: Vec<(String, &str)> = vec![
        ("/v1/ghp_PATHabcdefghijklmnopqrstuvwxyz0123".into(), "PATHabcdefghijklmnop"),
        ("/v1/keys/sk-ant-api03-PATHSEGabcdefghijklmnop/x".into(), "PATHSEGabcdefghijklmnop"),
        ("/v1/users/carol.path@example.com".into(), "carol.path"),
        (format!("/v1/{}", canary), canary),
        ("/v1/x?k=ghp%5FENCabcdefghijklmnopqrstuvwxyz0123".into(), "ENCabcdefghijklmnop"),
        ("/v1/x?k=ghp%255FDBLabcdefghijklmnopqrstuvwxyz0123".into(), "DBLabcdefghijklmnop"),
        ("/v1/x?k=Bearer+TOKPLUSabcdefghijklmnopqrstuvwxyz".into(), "TOKPLUSabcdefghijklmnop"),
        ("/v1/x?m=dave.enc%40example.org".into(), "dave.enc"),
        ("/v1/x?m=erin.dbl%2540example.org".into(), "erin.dbl"),
        // A secret glued to a word by ':', '@' or '|' (detectors match at a
        // word start), in the path and in the query.
        ("/v1/token:ghp_COLONPATHabcdefghijklmnopqrstuvwxyz".into(), "COLONPATHabcdefghij"),
        ("/v1/x?q=a:sk-ant-api03-COLONQRYabcdefghijklmnop".into(), "COLONQRYabcdefghijklmnop"),
        ("/v1/user@ghp_ATPATHabcdefghijklmnopqrstuvwxyz0123".into(), "ATPATHabcdefghijklmnop"),
        ("/v1/x?q=a|ghp_PIPEQRYabcdefghijklmnopqrstuvwxyz0".into(), "PIPEQRYabcdefghijklmnop"),
        ("/v1/x?q=a%7Cghp_PIPEENCabcdefghijklmnopqrstuvwxyz".into(), "PIPEENCabcdefghijklmnop"),
        // Five layers: more than MAX_DECODE_ROUNDS, refused unread.
        ("/v1/x?q=FIVELAYERS%2525252541".into(), "FIVELAYERS"),
    ];
    for (suffix, marker) in &cases {
        let url = format!("{}{}", base, suffix);
        let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &url, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{url}: {b}");
        assert!(!b.contains(marker), "{url}: the refusal quotes the value: {b}");
    }
    // A request naming an unknown manifest with a secret-like id.
    let id_marker = "ghp_manifestidabcdefghijklmnop";
    let (st, b) = call(
        &e.app,
        "POST",
        "/api/egress/proxy",
        Some(&tok),
        Some(json!({ "session_id": sid, "manifest_id": id_marker, "method": "GET", "url": format!("{}/v1/x", base) })),
    )
    .await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{b}");
    assert!(seen.lock().unwrap().is_empty(), "the upstream got a request");

    let stored = persisted_text(&e);
    assert!(stored.contains("denied"), "the refusals are audited");
    for (_, marker) in &cases {
        assert!(!stored.contains(marker), "{marker} was stored");
    }
    assert!(!stored.contains("manifestidabcdef"), "the unknown manifest id was stored");

    // Four layers is still decoded and checked, and a clean one is sent.
    let (st, b) = proxy_call(&e.app, &tok, &sid, "GET", &format!("{}/v1/x?q=%25252541", base), None).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn url_scan_text_decodes_each_layer() {
    let t = net::url_scan_text("/v1/a", Some("k=ghp%255Fx&m=a%2540b.c")).unwrap();
    assert!(t.contains("ghp%5Fx") && t.contains("ghp_x"), "{t}");
    assert!(t.contains("a@b.c"), "{t}");
    assert!(t.contains(" v1 a"), "path split into words: {t}");
    let t = net::url_scan_text("/v1/token:ghp_x", Some("q=a|b@c")).unwrap();
    assert!(t.contains("token ghp_x") && t.contains("a b c"), "':', '@', '|' split: {t}");
    assert!(t.contains("token:ghp_x") && t.contains("b@c"), "unsplit forms kept: {t}");
    assert!(net::url_scan_text("/v1", Some("q=%2525252541")).is_err());
    assert!(net::url_scan_text("/v1", Some("q=%25252541")).is_ok());
}

/// A looked-up answer is pinned: the client connects to it, not to DNS.
#[tokio::test]
async fn pinned_client_connects_to_the_looked_up_address() {
    let (addr, seen) = server(|_| http_ok("pinned", "")).await;
    let client = net::pinned_client("pinned.test", &[addr]).unwrap();
    let res = client.get(format!("http://pinned.test:{}/x", addr.port())).send().await.unwrap();
    assert_eq!(res.text().await.unwrap(), "pinned");
    assert!(seen.lock().unwrap()[0].to_ascii_lowercase().contains("host: pinned.test"));
}

// --- handoff -----------------------------------------------------------------

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = crate::sandbox::scrubbed_host_command("git").arg("-C").arg(dir).args(args).output().expect("git installed");
    assert!(out.status.success(), "git {:?}: {}", args, String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Guards: symlink/submodule filter, credential and memory paths, exact
/// commits and ancestry, repo confinement.
#[tokio::test]
async fn handoff_lists_files_without_credentials_memory_or_links() {
    let e = env();
    let repo = e.data_dir.join("workspace").join("proj");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "test@local"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let base = git(&repo, &["rev-parse", "HEAD"]);
    for (p, c) in [
        ("src/main.rs", "fn main() {}\n"),
        (".ssh/id_rsa", "not a real key\n"),
        ("Memory/notes.md", "private\n"),
        (".ENV.local", "X=1\n"),
        ("config/secrets.yaml", "a: b\n"),
        ("certs/server.PEM", "x\n"),
        ("home/.netrc", "x\n"),
        ("id_ed25519.pub", "x\n"),
        ("docs/memory.md", "about memory\n"),
    ] {
        let f = repo.join(p);
        std::fs::create_dir_all(f.parent().unwrap()).unwrap();
        std::fs::write(f, c).unwrap();
    }
    git(&repo, &["add", "."]);
    // A symlink and a submodule entry, added to the index directly so the
    // test needs no symlink privilege on Windows.
    let target = repo.join("link-target.txt");
    std::fs::write(&target, "../../.ssh/id_rsa").unwrap();
    let link_blob = git(&repo, &["hash-object", "-w", "link-target.txt"]);
    std::fs::remove_file(&target).unwrap();
    git(&repo, &["update-index", "--add", "--cacheinfo", &format!("120000,{},escape", link_blob)]);
    git(&repo, &["update-index", "--add", "--cacheinfo", &format!("160000,{},vendor/sub", base)]);
    git(&repo, &["commit", "-q", "-m", "head"]);
    let head = git(&repo, &["rev-parse", "HEAD"]);

    let req = |b: &str, h: &str, p: &str| json!({ "repo_path": p, "trusted_base_sha": b, "head_sha": h });
    let (st, body) = call(&e.app, "POST", "/api/egress/handoff", Some(ROOT), Some(req(&base, &head, "proj"))).await;
    assert_eq!(st, StatusCode::OK, "{body}");
    let v = j(&body);
    let mut files: Vec<String> = v["files"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_string()).collect();
    files.sort();
    assert_eq!(files, vec!["README.md", "docs/memory.md", "src/main.rs"]);
    let excluded = v["excluded"].to_string();
    for p in [".ssh/id_rsa", "Memory/notes.md", ".ENV.local", "config/secrets.yaml", "certs/server.PEM", "home/.netrc", "id_ed25519.pub", "escape", "vendor/sub"] {
        assert!(excluded.contains(p), "{p} not excluded: {excluded}");
    }
    assert!(excluded.contains("symlink") && excluded.contains("submodule"));
    assert!(v["note"].as_str().unwrap().contains("not scanned"));

    // Reversed (base is not an ancestor of head), short or unknown ids, and
    // paths outside the workspace are refused.
    for (b, h, p) in [
        (head.as_str(), base.as_str(), "proj"),
        (&base[..12], head.as_str(), "proj"),
        ("0123456789abcdef0123456789abcdef01234567", head.as_str(), "proj"),
        (base.as_str(), head.as_str(), ".."),
        (base.as_str(), head.as_str(), e.data_dir.to_str().unwrap()),
    ] {
        let (st, body) = call(&e.app, "POST", "/api/egress/handoff", Some(ROOT), Some(req(b, h, p))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{b} {h} {p}: {body}");
    }

    // A folder inside the workspace whose `.git` file points at a
    // repository outside it is refused.
    let outside = e.data_dir.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    git(&outside, &["init", "-q"]);
    git(&outside, &["config", "user.email", "test@local"]);
    git(&outside, &["config", "user.name", "Test"]);
    std::fs::write(outside.join("private.txt"), "x\n").unwrap();
    git(&outside, &["add", "."]);
    git(&outside, &["commit", "-q", "-m", "outside"]);
    let out_sha = git(&outside, &["rev-parse", "HEAD"]);
    let evil = e.data_dir.join("workspace").join("evil");
    std::fs::create_dir_all(&evil).unwrap();
    std::fs::write(evil.join(".git"), format!("gitdir: {}\n", outside.join(".git").display())).unwrap();
    let (st, body) = call(&e.app, "POST", "/api/egress/handoff", Some(ROOT), Some(req(&out_sha, &out_sha, "evil"))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("outside the gateway workspace") || body.contains(".git is a file"), "{body}");
}

mod model_rules;

/// A saved key is a known value: the proxy sends its own in the header and
/// refuses a body that holds any.
#[tokio::test]
async fn a_body_that_holds_another_saved_key_is_refused() {
    let e = env();
    let sid = session(&e.db, "api_ok");
    let tok = agent(&e.app, "alpha", &sid, &["egress.proxy"]).await;
    let (addr, seen) = server(|_| http_ok("ok", "")).await;
    register_via_router(&e.app, &entry(&addr.to_string())).await;
    let other = ["zzmade-up-", "key-saved-for-another"].concat();
    e.vault.set_key("egress:demo", ["zzmade-up-", "key-of-the-proxy"].concat());
    e.vault.set_key("egress:other", other.clone());
    let url = format!("http://{}/v1/x", addr);
    let (st, b) = proxy_call(&e.app, &tok, &sid, "POST", &url, Some("an ordinary body")).await;
    assert_eq!(st, StatusCode::OK, "{b}");
    assert_eq!(seen.lock().unwrap().len(), 1);
    let body = format!("here is {other}");
    let (st, _) = proxy_call(&e.app, &tok, &sid, "POST", &url, Some(&body)).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "a saved key was let out");
    assert_eq!(seen.lock().unwrap().len(), 1, "something was sent");
}
