//! The routes, through the whole router. The rules of saving are tested in
//! `store_tests.rs`.

use super::*;
use crate::db::Database;
use crate::principal::{Cap, DeviceScope};
use axum::body::Body;
use axum::http::Request;
use serde_json::Value;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const OWNER: &str = "owner-test-token-0123456789abcdef01234567";

fn temp_db() -> (tempfile::TempDir, Database) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::open(&dir.path().join("test.db")).unwrap();
    (dir, db)
}

fn app(dir: &std::path::Path, db: &Database) -> Router {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.to_path_buf();
    cfg.db_path = dir.join("test.db");
    cfg.auth_token = OWNER.into();
    crate::api::build_router(AppState {
        db: db.clone(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, OWNER).unwrap(),
        config: cfg,
        vault: Default::default(),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: Default::default(),
        agents: Default::default(),
        messaging: Default::default(),
        blackboard: Default::default(),
        offline: Default::default(),
        engine: Default::default(),
        ecosystem: Default::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    })
}

async fn call(app: &Router, token: Option<&str>, method: &str, uri: &str, sent: Value) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri(uri).header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let answer = app.clone().oneshot(request.body(Body::from(sent.to_string())).unwrap()).await.unwrap();
    let status = answer.status();
    let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn owner(app: &Router, method: &str, uri: &str, sent: Value) -> (StatusCode, Value) {
    call(app, Some(OWNER), method, uri, sent).await
}

fn new_document(content: &str) -> Value {
    json!({ "kind": "doc", "title": "Plan", "content": content })
}

/// A document made through the route, and the address of it.
async fn made(app: &Router) -> String {
    let (status, answer) = owner(app, "POST", "/api/artifacts", new_document("one")).await;
    assert_eq!(status, StatusCode::CREATED, "{answer}");
    format!("/api/artifacts/{}", answer["document"]["id"].as_str().unwrap())
}

async fn versions(app: &Router, at: &str) -> usize {
    owner(app, "GET", at, json!({})).await.1["versions"].as_array().unwrap().len()
}

#[tokio::test]
async fn the_owner_saves_reads_and_deletes() {
    let (dir, db) = temp_db();
    let app = app(dir.path(), &db);
    let at = made(&app).await;
    let next = json!({ "base_version": 1, "content": "two" });
    assert_eq!(owner(&app, "POST", &format!("{at}/versions"), next.clone()).await.0, StatusCode::CREATED);
    let (status, answer) = owner(&app, "POST", &format!("{at}/versions"), next).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");

    let (_, read) = owner(&app, "GET", &at, json!({})).await;
    // The newest text once; no version carries its text here.
    assert_eq!((&read["content"], &read["versions"][1]["made_by"]), (&json!("two"), &json!("owner")));
    assert!(read["versions"].as_array().unwrap().iter().all(|v| v.get("content").is_none()), "{read}");
    assert_eq!(versions(&app, &at).await, 2);
    let (status, old) = owner(&app, "GET", &format!("{at}/versions/1"), json!({})).await;
    assert_eq!((status, &old["version"]["content"], &old["version"]["version"]), (StatusCode::OK, &json!("one"), &json!(1)));
    for missing in ["9", "x"] {
        let (status, answer) = owner(&app, "GET", &format!("{at}/versions/{missing}"), json!({})).await;
        assert_eq!((status, answer["error"].as_str()), (StatusCode::NOT_FOUND, Some("That version does not exist.")), "{missing}");
    }
    let (_, listed) = owner(&app, "GET", "/api/artifacts", json!({})).await;
    assert_eq!(listed["documents"].as_array().unwrap().len(), 1);

    // A delete names the version it was decided on.
    for (query, wanted) in [("", StatusCode::BAD_REQUEST), ("?base_version=1", StatusCode::CONFLICT)] {
        let (status, answer) = owner(&app, "DELETE", &format!("{at}{query}"), json!({})).await;
        assert_eq!(status, wanted, "{query}: {answer}");
        assert!(answer["error"].as_str().unwrap().contains(if query.is_empty() { "base_version" } else { "Not deleted" }), "{answer}");
    }
    assert_eq!(versions(&app, &at).await, 2);
    assert_eq!(owner(&app, "DELETE", &format!("{at}?base_version=2"), json!({})).await.0, StatusCode::NO_CONTENT);
    assert_eq!(owner(&app, "GET", &at, json!({})).await.0, StatusCode::NOT_FOUND);
}

/// The longest text there is, written the longest way JSON allows, fits in a
/// request; a request past the limit is told that it is too large.
#[tokio::test]
async fn the_longest_text_fits_and_a_larger_request_says_so() {
    let (dir, db) = temp_db();
    let app = app(dir.path(), &db);
    let send = |body: String| {
        let app = app.clone();
        async move {
            let request = Request::post("/api/artifacts")
                .header("authorization", format!("Bearer {OWNER}"))
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap();
            let answer = app.oneshot(request).await.unwrap();
            let status = answer.status();
            let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX).await.unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    };
    // Twelve bytes a character: one outside the basic plane, as two escapes.
    let longest = format!("{0}ud83d{0}ude00", '\\').repeat(store::MAX_TEXT);
    let body = |text: &str| format!(r#"{{"kind":"doc","title":"t","content":"{text}"}}"#);
    let (status, answer) = send(body(&longest)).await;
    assert_eq!(status, StatusCode::CREATED, "{}", &answer[..answer.len().min(200)]);
    let (status, answer) = send(body(&"x".repeat(3_000_000))).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{answer}");
    assert!(answer.contains("too large"), "{answer}");
}

#[tokio::test]
async fn unknown_fields_are_refused() {
    let (dir, db) = temp_db();
    let app = app(dir.path(), &db);
    let at = made(&app).await;
    for extra in ["made_by", "made_at", "id"] {
        let mut new = new_document("text");
        new[extra] = json!("someone");
        assert_eq!(owner(&app, "POST", "/api/artifacts", new).await.0, StatusCode::BAD_REQUEST, "{extra}");
        let mut next = json!({ "base_version": 1, "content": "text" });
        next[extra] = json!("someone");
        assert_eq!(owner(&app, "POST", &format!("{at}/versions"), next).await.0, StatusCode::BAD_REQUEST, "{extra}");
    }
    assert_eq!(versions(&app, &at).await, 1);
}

#[tokio::test]
async fn a_refusal_repeats_nothing_that_was_sent() {
    let (dir, db) = temp_db();
    let app = app(dir.path(), &db);
    let at = made(&app).await;
    let key = format!("sk-{}", "a1B2c3D4".repeat(6));
    let sent = [
        ("/api/artifacts".to_string(), new_document(&key)),
        // The key where a number belongs.
        (format!("{at}/versions"), json!({ "base_version": key, "content": "x" })),
    ];
    for (uri, body) in sent {
        let (status, answer) = owner(&app, "POST", &uri, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(answer["error"].is_string() && !answer.to_string().contains(&key), "{answer}");
    }
}

#[tokio::test]
async fn a_failed_read_is_an_error_not_an_empty_list() {
    let (dir, db) = temp_db();
    let app = app(dir.path(), &db);
    let at = made(&app).await;
    db.with_conn(|c| Ok(c.execute_batch("UPDATE artifacts SET title = x'ff'")?)).unwrap();
    for uri in ["/api/artifacts", at.as_str()] {
        let (status, answer) = owner(&app, "GET", uri, json!({})).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{uri}: {answer}");
        assert!(answer.get("documents").is_none());
    }
}

#[tokio::test]
async fn only_the_owner_reaches_any_route() {
    let (dir, db) = temp_db();
    let session = db.create_session("s", "local_only", "qwen3", "ollama", "Auto", "Simple", "native").unwrap();
    let agent = crate::principal::IssueAgent {
        agent_id: "a".into(),
        session_id: session.id,
        caps: vec![Cap::ToolsCall],
        max_sandbox_mode: None,
        ttl_minutes: None,
        max_calls: None,
        max_depth: None,
    };
    let (_, agent) = crate::principal::issue_agent(&db, &agent).unwrap();
    let phone = crate::principal::IssueDevice { name: "p".into(), scopes: vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals], ttl_days: None };
    let (_, phone) = crate::principal::issue_device(&db, &phone).unwrap();
    let app = app(dir.path(), &db);
    let at = made(&app).await;

    let routes = [
        ("GET", "/api/artifacts".to_string()),
        ("POST", "/api/artifacts".to_string()),
        ("GET", at.clone()),
        ("POST", format!("{at}/versions")),
        ("GET", format!("{at}/versions/1")),
        ("DELETE", format!("{at}?base_version=1")),
    ];
    for (method, uri) in &routes {
        for (token, wanted) in [(None, StatusCode::UNAUTHORIZED), (Some(&phone), StatusCode::FORBIDDEN), (Some(&agent), StatusCode::FORBIDDEN)] {
            let (status, _) = call(&app, token.map(String::as_str), method, uri, new_document("x")).await;
            assert_eq!(status, wanted, "{method} {uri}");
        }
    }
    assert_eq!(versions(&app, &at).await, 1);
}
