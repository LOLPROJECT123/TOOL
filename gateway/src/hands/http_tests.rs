use crate::api::AppState;
use crate::db::Database;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";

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

#[tokio::test]
async fn the_status_address_is_for_the_owner_only() {
    let dir = tempfile::tempdir().unwrap();
    let state = state(dir.path());
    let db = state.db.clone();
    // The handler asks for the owner itself, also with no sign-in layer around
    // it.
    let bare = crate::hands::routes().with_state(state.clone());
    let request = Request::builder().uri("/hands/status").body(Body::empty()).unwrap();
    assert_eq!(bare.oneshot(request).await.unwrap().status(), StatusCode::UNAUTHORIZED);
    let app = crate::api::build_router(state);
    let (_, agent) = crate::principal::issue_agent(
        &db,
        &crate::principal::IssueAgent {
            agent_id: "helper".into(),
            session_id: "s1".into(),
            caps: vec![crate::principal::Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (_, phone) = crate::principal::issue_device(
        &db,
        &crate::principal::IssueDevice {
            name: "phone".into(),
            scopes: vec![crate::principal::DeviceScope::ReadApprovals],
            ttl_days: None,
        },
    )
    .unwrap();
    // The address takes no input: fields sent to it change nothing.
    let plain = "/api/hands/status";
    let with_fields = "/api/hands/status?state=on&actor=owner&available=true";
    for (uri, token, expected) in [
        (plain, ROOT, StatusCode::OK),
        (plain, agent.as_str(), StatusCode::FORBIDDEN),
        (plain, phone.as_str(), StatusCode::FORBIDDEN),
        (plain, "", StatusCode::UNAUTHORIZED),
        (with_fields, ROOT, StatusCode::OK),
        (with_fields, agent.as_str(), StatusCode::FORBIDDEN),
    ] {
        let request = Request::builder()
            .uri(uri)
            .header("host", "127.0.0.1:7700")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), expected);
        if expected == StatusCode::OK {
            let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
            let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                body,
                serde_json::json!({
                    "available": false,
                    "state": "off",
                    "why": "Computer control is not built into this version yet."
                })
            );
        }
    }
}

#[tokio::test]
async fn trace_report_route_is_owner_only_read_only_and_deterministic() {
    use crate::hands::desk::{Decided, Outcome, Record, StepRecord};
    use crate::hands::record_db::{SqliteRecord, RECORD_DB_FILE};
    use crate::hands::trace_report::{verify_report, TraceReport};
    use crate::hands::types::Kind;
    use std::time::{Duration, UNIX_EPOCH};
    use uuid::Uuid;

    let dir = tempfile::tempdir().unwrap();
    let state = state(dir.path());
    let db = state.db.clone();
    let db_path = dir.path().join(RECORD_DB_FILE);

    // Handler enforces OwnerOnly even without outer middleware.
    let bare = crate::hands::routes().with_state(state.clone());
    let req = Request::builder().uri("/hands/trace-report").body(Body::empty()).unwrap();
    assert_eq!(bare.oneshot(req).await.unwrap().status(), StatusCode::UNAUTHORIZED);

    let app = crate::api::build_router(state);
    let (_, agent) = crate::principal::issue_agent(
        &db,
        &crate::principal::IssueAgent {
            agent_id: "helper-trace".into(),
            session_id: "s-trace".into(),
            caps: vec![crate::principal::Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let (_, phone) = crate::principal::issue_device(
        &db,
        &crate::principal::IssueDevice {
            name: "phone-trace".into(),
            scopes: vec![crate::principal::DeviceScope::ReadApprovals],
            ttl_days: None,
        },
    )
    .unwrap();

    // Non-owner and unauthenticated callers are strictly refused.
    for (token, expected) in [
        (agent.as_str(), StatusCode::FORBIDDEN),
        (phone.as_str(), StatusCode::FORBIDDEN),
        ("", StatusCode::UNAUTHORIZED),
    ] {
        let req = Request::builder()
            .uri("/api/hands/trace-report")
            .header("host", "127.0.0.1:7700")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), expected);
    }

    // No hands.db present -> 200 with empty honest report, zero files created.
    assert!(!db_path.exists());
    let req = Request::builder()
        .uri("/api/hands/trace-report")
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(resp.into_body(), 16_384).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["available"], serde_json::json!(false));
    assert_eq!(body["state"], serde_json::json!("off"));
    assert_eq!(body["why"], serde_json::json!(crate::hands::NOT_BUILT));
    let empty_report: TraceReport = serde_json::from_value(body["report"].clone()).unwrap();
    assert_eq!(empty_report.step_count, 0);
    assert!(empty_report.steps.is_empty());
    verify_report(&empty_report).unwrap();
    assert!(!db_path.exists(), "GET /hands/trace-report must not create hands.db");

    // Unknown query param -> JSON 400 with available == false.
    let req = Request::builder()
        .uri("/api/hands/trace-report?unexpected=1")
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["available"], serde_json::json!(false));
    assert_eq!(body["error"], serde_json::json!("Invalid trace report query parameters."));

    // Invalid session_id query params -> JSON 400 with available == false.
    let too_long = "a".repeat(129);
    for bad_uri in [
        "/api/hands/trace-report?session_id=%20".to_string(),
        "/api/hands/trace-report?session_id=../x".to_string(),
        "/api/hands/trace-report?session_id=..%2Fx".to_string(),
        "/api/hands/trace-report?session_id=a%5Cb".to_string(),
        "/api/hands/trace-report?session_id=a%00b".to_string(),
        "/api/hands/trace-report?session_id=a%E2%80%8Bb".to_string(),
        format!("/api/hands/trace-report?session_id={too_long}"),
    ] {
        let req = Request::builder()
            .uri(&bad_uri)
            .header("host", "127.0.0.1:7700")
            .header("authorization", format!("Bearer {ROOT}"))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "expected 400 for {bad_uri}");
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["available"], serde_json::json!(false));
        assert_eq!(body["error"], serde_json::json!("Invalid session_id."));
    }

    // Persist real rows in hands.db and confirm deterministic canonical SHA-256.
    let session = Uuid::new_v4();
    let record = SqliteRecord::open(&db_path).unwrap();
    let step_1 = StepRecord {
        id: Uuid::new_v4(),
        session,
        at: UNIX_EPOCH + Duration::from_millis(1_000),
        program: "notepad.exe".into(),
        step: "press".into(),
        element: Some((Kind::Button, "Save".into())),
        text: None,
        decided: Decided::OwnerYes,
    };
    let step_2 = StepRecord {
        id: Uuid::new_v4(),
        session,
        at: UNIX_EPOCH + Duration::from_millis(2_000),
        program: "notepad.exe".into(),
        step: "type".into(),
        element: Some((Kind::TextField, "Editor".into())),
        text: Some("hello".into()),
        decided: Decided::FreeStep,
    };
    record.before(&step_1).unwrap();
    record.after(step_1.id, Outcome::Done).unwrap();
    record.before(&step_2).unwrap();
    record.after(step_2.id, Outcome::Unconfirmed).unwrap();
    drop(record);

    let mut digests = Vec::new();
    for uri in [
        "/api/hands/trace-report".to_string(),
        format!("/api/hands/trace-report?session_id={session}"),
    ] {
        let req = Request::builder()
            .uri(&uri)
            .header("host", "127.0.0.1:7700")
            .header("authorization", format!("Bearer {ROOT}"))
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 16_384).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["available"], serde_json::json!(false));
        assert_eq!(body["state"], serde_json::json!("off"));
        let report: TraceReport = serde_json::from_value(body["report"].clone()).unwrap();
        assert_eq!(report.session_id, session.to_string());
        assert_eq!(report.step_count, 2);
        assert_eq!(report.steps[0].id, step_1.id.to_string());
        assert_eq!(report.steps[1].id, step_2.id.to_string());
        verify_report(&report).unwrap();
        digests.push(report.report_sha256);
    }
    assert_eq!(digests[0], digests[1]);
}
