//! Other computers. TOOL cannot link another computer yet, so there is nothing
//! to list and nothing to act on: the one route says so.

use crate::api::AppState;
use crate::principal::OwnerOnly;
use axum::extract::State;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use std::sync::{Arc, RwLock};

/// Linked computers. Nothing adds to it until linking exists.
#[derive(Clone, Default)]
pub struct FleetState {
    pub nodes: Arc<RwLock<Vec<serde_json::Value>>>,
}

/// Routes under `/api/fleet`.
pub fn routes() -> Router<AppState> {
    Router::new().route("/overview", get(overview))
}

async fn overview(_: OwnerOnly, State(state): State<AppState>) -> impl IntoResponse {
    Json(serde_json::json!({
        "linking_available": false,
        "transports": [],
        "devices": [],
        "nodes": state.fleet.nodes.read().unwrap().clone(),
        "services": [],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::principal::Principal;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use serde_json::{json, Value};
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
            fleet: FleetState::default(),
            agents: crate::agents::AgentState::default(),
            messaging: crate::messaging::MessagingState::default(),
            blackboard: crate::blackboard::BlackboardState::default(),
            offline: crate::offline::OfflineState::default(),
            engine: crate::harness_engine::EngineRuntimeState::default(),
            ecosystem: crate::local_engines::EcosystemState::default(),
            bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        }
    }

    async fn call(app: &Router, method: &str, uri: &str, token: Option<&str>) -> (StatusCode, Value) {
        let mut b = Request::builder().method(method).uri(uri).header("host", "127.0.0.1:7700");
        if let Some(t) = token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        let req = b.header("content-type", "application/json").body(Body::from("{}")).unwrap();
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[tokio::test]
    async fn the_overview_lists_nothing_and_says_linking_is_not_available() {
        let dir = tempfile::tempdir().unwrap();
        let app = crate::api::build_router(state(dir.path()));
        let (status, v) = call(&app, "GET", "/api/fleet/overview", Some(ROOT)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            v,
            json!({ "linking_available": false, "transports": [], "devices": [], "nodes": [], "services": [] })
        );
    }

    /// An agent, a helper that agent made, and a phone, each with its token.
    fn others(s: &AppState) -> [(Principal, String); 3] {
        let sid = s.db.create_session("c", "local_only", "m", "ollama", "Auto", "Simple", "native").unwrap().id;
        let (agent, agent_token) = crate::principal::issue_agent(
            &s.db,
            &crate::principal::IssueAgent {
                agent_id: "coder".into(),
                session_id: sid.clone(),
                caps: vec![crate::principal::Cap::ToolsCall],
                max_sandbox_mode: None,
                ttl_minutes: None,
                max_calls: None,
                max_depth: Some(1),
            },
        )
        .unwrap();
        let (helper, helper_token) = crate::principal::delegation::delegate(
            &s.db,
            &agent,
            &crate::principal::delegation::DelegateReq {
                caps: vec![],
                max_sandbox_mode: None,
                ttl_minutes: None,
                max_calls: None,
            },
        )
        .unwrap();
        let (phone, phone_token) = crate::principal::issue_device(
            &s.db,
            &crate::principal::IssueDevice {
                name: "phone".into(),
                scopes: vec![crate::principal::DeviceScope::ReadApprovals],
                ttl_days: None,
            },
        )
        .unwrap();

        [
            (Principal::Agent(agent), agent_token),
            (Principal::Agent(helper), helper_token),
            (Principal::Device(phone), phone_token),
        ]
    }

    #[tokio::test]
    async fn the_overview_is_for_the_owner_only() {
        let dir = tempfile::tempdir().unwrap();
        let s = state(dir.path());
        let others = others(&s);
        let app = crate::api::build_router(s.clone());
        assert_eq!(call(&app, "GET", "/api/fleet/overview", None).await.0, StatusCode::UNAUTHORIZED);
        for (who, token) in others {
            assert_eq!(call(&app, "GET", "/api/fleet/overview", Some(&token)).await.0, StatusCode::FORBIDDEN);
            // The handler checks for itself, without the middleware in front.
            let bare = routes().layer(axum::Extension(who)).with_state(s.clone());
            assert_eq!(call(&bare, "GET", "/overview", None).await.0, StatusCode::FORBIDDEN);
        }
    }

    /// The outer fallback stands in for the static file service, which answers
    /// 405 to a POST, so these hold with or without a built web app.
    #[tokio::test]
    async fn an_unknown_gateway_address_answers_404_after_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let s = state(dir.path());
        let others = others(&s);
        let app = crate::api::build_router(s).fallback(|| async { StatusCode::METHOD_NOT_ALLOWED });
        let unknown = [
            "/api/fleet/pair",
            "/api/fleet/kill-switch",
            "/api/fleet/borrow",
            "/api/fleet/reclaim/node_mac_bridge",
            "/api/no-such-address",
            "/api/sessions/x/no-such-address",
        ];
        for path in unknown {
            for method in ["GET", "POST"] {
                assert_eq!(call(&app, method, path, Some(ROOT)).await.0, StatusCode::NOT_FOUND, "{method} {path}");
                assert_eq!(call(&app, method, path, None).await.0, StatusCode::UNAUTHORIZED, "{method} {path}");
                // Agents, helpers and phones reach only their listed routes.
                for (_, token) in &others {
                    assert_eq!(call(&app, method, path, Some(token)).await.0, StatusCode::FORBIDDEN, "{method} {path}");
                }
            }
        }
        // A known address with the wrong method is still 405.
        assert_eq!(call(&app, "POST", "/api/fleet/overview", Some(ROOT)).await.0, StatusCode::METHOD_NOT_ALLOWED);
        // Public addresses and bare /api are as before.
        assert_eq!(call(&app, "GET", "/api/auth/bootstrap", None).await.0, StatusCode::GONE);
        for path in ["/api", "/api/"] {
            assert_eq!(call(&app, "GET", path, None).await.0, StatusCode::METHOD_NOT_ALLOWED, "{path}");
        }
    }
}
