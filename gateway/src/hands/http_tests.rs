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
