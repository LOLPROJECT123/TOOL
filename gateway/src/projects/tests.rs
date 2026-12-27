use super::*;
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

async fn call(app: &Router, token: Option<&str>, method: &str, sent: Value) -> (StatusCode, Value) {
    let mut request = Request::builder().method(method).uri("/api/projects/pins").header("content-type", "application/json");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let answer = app.clone().oneshot(request.body(Body::from(sent.to_string())).unwrap()).await.unwrap();
    let status = answer.status();
    let bytes = axum::body::to_bytes(answer.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn set(app: &Router, id: &str, pinned: bool) -> (StatusCode, Value) {
    call(app, Some(OWNER), "POST", json!({ "workspace_id": id, "pinned": pinned })).await
}

fn ids(answer: &Value) -> Vec<&str> {
    answer["pins"].as_array().unwrap().iter().map(|p| p["workspace_id"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn pin_and_unpin_touch_one_entry_and_repeat_safely() {
    let (dir, db) = temp_db();
    let app = app(dir.path(), &db);
    let (status, first) = set(&app, "default", true).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    set(&app, "apps/a@host:1", true).await;
    // Again: the place and the time stay.
    let (_, again) = set(&app, "default", true).await;
    assert_eq!(ids(&again), ["default", "apps/a@host:1"]);
    assert_eq!(again["pins"][0]["pinned_at"], first["pins"][0]["pinned_at"]);
    for _ in 0..2 {
        let (status, left) = set(&app, "default", false).await;
        assert_eq!((status, ids(&left)), (StatusCode::OK, vec!["apps/a@host:1"]));
    }
    assert_eq!(ids(&call(&app, Some(OWNER), "GET", json!({})).await.1), ["apps/a@host:1"]);
}

#[tokio::test]
async fn bad_ids_fields_and_one_pin_too_many_are_refused() {
    let (dir, db) = temp_db();
    let app = app(dir.path(), &db);
    let long = "a".repeat(MAX_ID + 1);
    for body in [
        json!({ "workspace_id": "", "pinned": true }),
        json!({ "workspace_id": long, "pinned": true }),
        json!({ "workspace_id": "a b", "pinned": true }),
        json!({ "workspace_id": "a" }),
        json!({ "workspace_id": "a", "pinned": true, "pinned_at": "2000-01-01" }),
    ] {
        let (status, answer) = call(&app, Some(OWNER), "POST", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert!(answer["error"].is_string() && !answer.to_string().contains(&long), "{answer}");
    }
    assert_eq!(set(&app, &long[1..], true).await.0, StatusCode::OK);
    for n in 1..MAX_PINS {
        assert_eq!(set(&app, &format!("w{n}"), true).await.0, StatusCode::OK, "{n}");
    }
    let (status, answer) = set(&app, "one-more", true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(answer["error"].as_str().unwrap().contains("Unpin one"), "{answer}");
    // One that is already there is no new pin.
    let (status, full) = set(&app, "w1", true).await;
    assert_eq!((status, ids(&full).len()), (StatusCode::OK, MAX_PINS as usize));
}

#[tokio::test]
async fn an_id_shaped_like_a_key_is_not_stored_and_can_still_be_unpinned() {
    let (dir, db) = temp_db();
    let app = app(dir.path(), &db);
    let key = format!("sk-{}", "a1B2c3D4".repeat(6));
    let (status, answer) = set(&app, &key, true).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    assert!(answer["error"].is_string() && !answer.to_string().contains(&key), "{answer}");
    assert!(list(&db).unwrap().is_empty());
    // One already there, from before this check, can be taken out.
    pin(&db, &key, true).unwrap();
    let (status, left) = set(&app, &key, false).await;
    assert_eq!((status, ids(&left).len()), (StatusCode::OK, 0));
}

#[tokio::test]
async fn only_the_owner_reaches_the_pins() {
    let (dir, db) = temp_db();
    let session = db.create_session("s", "local_only", "qwen3", "ollama", "Auto", "Simple", "native").unwrap();
    let agent = crate::principal::IssueAgent { agent_id: "a".into(), session_id: session.id, caps: vec![Cap::ToolsCall], max_sandbox_mode: None, ttl_minutes: None, max_calls: None, max_depth: None };
    let (_, agent) = crate::principal::issue_agent(&db, &agent).unwrap();
    let phone = crate::principal::IssueDevice { name: "p".into(), scopes: vec![DeviceScope::ReadApprovals, DeviceScope::DecideApprovals], ttl_days: None };
    let (_, phone) = crate::principal::issue_device(&db, &phone).unwrap();
    let app = app(dir.path(), &db);
    for method in ["GET", "POST"] {
        for (token, wanted) in [(None, StatusCode::UNAUTHORIZED), (Some(&phone), StatusCode::FORBIDDEN), (Some(&agent), StatusCode::FORBIDDEN)] {
            let body = json!({ "workspace_id": "x", "pinned": true });
            assert_eq!(call(&app, token.map(String::as_str), method, body).await.0, wanted, "{method}");
        }
    }
    assert!(list(&db).unwrap().is_empty());
}

#[tokio::test]
async fn a_failed_read_is_an_error_not_no_pins() {
    let (dir, db) = temp_db();
    let app = app(dir.path(), &db);
    set(&app, "default", true).await;
    db.with_conn(|c| Ok(c.execute_batch("UPDATE project_pins SET pinned_at = x'ff'")?)).unwrap();
    let (status, answer) = call(&app, Some(OWNER), "GET", json!({})).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{answer}");
    assert!(answer.get("pins").is_none());
}

#[test]
fn reading_does_not_wait_for_a_writer() {
    let (dir, db) = temp_db();
    pin(&db, "default", true).unwrap();
    let other = Connection::open(dir.path().join("test.db")).unwrap();
    other.execute_batch("BEGIN IMMEDIATE; DELETE FROM project_pins;").unwrap();
    assert_eq!(list(&db).unwrap().len(), 1);
}

#[test]
fn an_existing_database_gets_the_table_and_keeps_its_rows() {
    let (dir, db) = temp_db();
    let chat = db.create_session("kept", "local_only", "qwen3", "ollama", "Auto", "Simple", "native").unwrap();
    db.with_conn(|c| Ok(c.execute_batch("DROP TABLE project_pins;")?)).unwrap();
    drop(db);
    let path = dir.path().join("test.db");
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let open = || {
            start.wait();
            Database::open(&path).map(drop)
        };
        for one in [scope.spawn(open), scope.spawn(open)] {
            one.join().unwrap().unwrap();
        }
    });
    let db = Database::open(&path).unwrap();
    assert!(list(&db).unwrap().is_empty());
    let title: String = db.with_conn(|c| Ok(c.query_row("SELECT title FROM sessions WHERE id = ?1", [&chat.id], |r| r.get(0))?)).unwrap();
    assert_eq!(title, "kept");
}
