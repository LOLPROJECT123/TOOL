//! Made-up interface lists, and who may ask for the real one.

use super::checks::{accepted, private_address, routes_of, Interface, Kind};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use std::net::{IpAddr, SocketAddr};
use tower::ServiceExt;

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn tunnel(addresses: &[&str]) -> Interface {
    Interface {
        name: "tun-test".into(),
        kind: Kind::Tunnel,
        addresses: addresses.iter().map(|a| ip(a)).collect(),
        routes: Some(Vec::new()),
    }
}

/// A tunnel on 10.0.0.1 with this route through it.
fn routed(destination: &str, prefix: u8) -> Interface {
    Interface { routes: Some(vec![(ip(destination), prefix)]), ..tunnel(&["10.0.0.1"]) }
}

#[test]
fn private_ranges_are_accepted() {
    for a in [
        "10.0.0.1", "10.255.255.254", "172.16.0.1", "172.31.255.254", "192.168.1.5",
        "100.64.0.1", "100.127.255.254", "fc00::1", "fd12:3456::9",
    ] {
        assert!(private_address(ip(a)).is_ok(), "{a}");
    }
}

#[test]
fn everything_else_is_refused() {
    for a in [
        "0.0.0.0", "::", "127.0.0.1", "::1", "169.254.3.4", "fe80::1", "224.0.0.1", "ff02::1",
        "255.255.255.255", "8.8.8.8", "172.15.255.255", "172.32.0.1", "192.169.0.1",
        "100.63.255.255", "100.128.0.1", "2001:db8::1", "fec0::1", "fbff::1",
        "::ffff:10.0.0.1", "::ffff:192.168.1.5", "::ffff:8.8.8.8", "::ffff:127.0.0.1",
    ] {
        assert!(private_address(ip(a)).is_err(), "{a}");
    }
    assert_eq!(private_address(ip("::ffff:10.0.0.1")), Err("an IPv4 address written as IPv6"));
}

#[test]
fn a_tunnel_offers_only_its_private_addresses() {
    let got = accepted(&tunnel(&["fe80::1", "10.77.84.1", "8.8.8.8", "fd00::1"]));
    assert_eq!(got, Ok(vec![ip("10.77.84.1"), ip("fd00::1")]));
}

#[test]
fn only_a_tunnel_is_accepted() {
    for kind in [Kind::Wifi, Kind::Ethernet, Kind::Loopback, Kind::Unknown] {
        let other = Interface { kind, ..tunnel(&["10.0.0.1"]) };
        assert!(accepted(&other).is_err(), "{kind:?}");
    }
}

#[test]
fn a_route_to_any_public_address_is_refused() {
    for (destination, prefix) in [
        // All, halves and smaller pieces.
        ("0.0.0.0", 0), ("128.0.0.0", 1), ("0.0.0.0", 5), ("8.0.0.0", 7), ("8.8.8.8", 32),
        ("::", 0), ("8000::", 1), ("2000::", 3), ("2001:db8::", 64),
        // Partly private, partly public.
        ("10.0.0.0", 7), ("172.0.0.0", 8), ("172.16.0.0", 11), ("192.0.0.0", 8), ("192.168.0.0", 15),
        ("100.0.0.0", 8), ("fc00::", 6), ("224.0.0.0", 3), ("169.0.0.0", 8), ("fe00::", 9),
        ("::ffff:10.0.0.0", 104),
    ] {
        assert!(accepted(&routed(destination, prefix)).is_err(), "{destination}/{prefix}");
    }
}

#[test]
fn routes_that_stay_private_or_nearby_are_accepted() {
    for (destination, prefix) in [
        ("10.0.0.0", 8), ("10.77.84.0", 24), ("172.16.0.0", 12), ("192.168.0.0", 16),
        ("100.64.0.0", 10), ("100.100.100.100", 32), ("fc00::", 7), ("fd7a:115c::", 48),
        ("127.0.0.0", 8), ("::1", 128), ("169.254.0.0", 16), ("fe80::", 64),
        ("224.0.0.0", 4), ("ff00::", 8), ("255.255.255.255", 32), ("10.0.0.255", 32),
    ] {
        assert!(accepted(&routed(destination, prefix)).is_ok(), "{destination}/{prefix}");
    }
}

#[test]
fn only_the_route_to_an_own_address_does_not_count() {
    let own = |destination: &str, prefix| Interface {
        addresses: vec![ip("10.0.0.1"), ip("2001:db8::7")],
        ..routed(destination, prefix)
    };
    assert!(accepted(&own("2001:db8::7", 128)).is_ok());
    assert!(accepted(&own("2001:db8::8", 128)).is_err());
    assert!(accepted(&own("2001:db8::7", 64)).is_err());
}

#[test]
fn an_unread_route_table_or_an_unnumbered_interface_is_refused() {
    let unread = Interface { routes: None, ..tunnel(&["10.0.0.1"]) };
    assert!(accepted(&unread).is_err());
    let table = [(3, ip("0.0.0.0"), 0), (0, ip("0.0.0.0"), 0), (4, ip("10.0.0.0"), 8)];
    assert_eq!(routes_of(Some(&table), &[0, 0]), None);
    assert_eq!(routes_of(None, &[3, 0]), None);
    assert_eq!(routes_of(Some(&table), &[0, 4]), Some(vec![(ip("10.0.0.0"), 8)]));
}

#[test]
fn a_tunnel_without_a_private_address_says_why() {
    assert_eq!(accepted(&tunnel(&[])), Err("It has no address.".to_string()));
    let why = accepted(&tunnel(&["169.254.0.9"])).unwrap_err();
    assert!(why.ends_with("a link-local address."), "{why}");
}

#[test]
fn the_answer_says_it_is_not_built_and_when_it_cannot_tell() {
    let wifi = Interface { kind: Kind::Wifi, ..tunnel(&["10.0.0.2"]) };
    let answer = super::answer(Ok(vec![tunnel(&["10.0.0.1"]), wifi]));
    assert_eq!(answer["phone_access"], "not_built");
    assert_eq!(answer["can_tell"], true);
    assert_eq!(answer["interfaces"][0]["accepted"], true);
    assert_eq!(answer["interfaces"][0]["accepted_addresses"][0], "10.0.0.1");
    assert_eq!(answer["interfaces"][1]["accepted"], false);
    assert_eq!(answer["interfaces"][1]["kind"], "wifi");
    assert_eq!(answer["interfaces"][1]["accepted_addresses"], serde_json::json!([]));
    assert_eq!(answer["interfaces"][0]["carries_other_traffic"], false);
    assert!(answer["reason"].is_null());
    let unread = super::answer(Err("no".into()));
    assert_eq!(unread["can_tell"], false);
    assert_eq!(unread["reason"], "no");
    assert_eq!(unread["interfaces"], serde_json::json!([]));
}

#[test]
fn a_failed_reading_task_gives_a_fixed_sentence() {
    let failed = super::answer(super::finished(Err("some internal text")));
    assert_eq!(failed["reason"], "TOOL couldn't read the list of interfaces.");
    assert_eq!(failed["can_tell"], false);
}

pub(super) const OWNER: &str = "owner-test-token-0123456789abcdef01234567";

pub(super) fn app_state(data: &std::path::Path) -> crate::api::AppState {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data.to_path_buf();
    cfg.db_path = data.join("harness.db");
    cfg.auth_token = OWNER.into();
    crate::api::AppState {
        db: crate::db::Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, OWNER).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::with_backend(std::sync::Arc::new(
            crate::providers::keychain::MemoryFallbackKeychain::default(),
        )),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Default::default(),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: Default::default(),
        agents: Default::default(),
        messaging: Default::default(),
        blackboard: Default::default(),
        offline: Default::default(),
        engine: Default::default(),
        ecosystem: Default::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    }
}

/// Status only: the body holds this computer's addresses and is never read.
async fn status(app: &axum::Router, token: Option<&str>, peer: Option<[u8; 4]>) -> StatusCode {
    let mut request = Request::get("/api/phone-access/networks").header("host", "127.0.0.1:7700");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let mut request = request.body(Body::empty()).unwrap();
    if let Some(peer) = peer {
        let peer = SocketAddr::from((peer, 5555));
        request.extensions_mut().insert(axum::extract::ConnectInfo(peer));
    }
    app.clone().oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn only_the_owner_on_this_computer_gets_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(app_state(dir.path()));
    let token = |uri: &'static str, body: serde_json::Value| {
        let app = app.clone();
        async move {
            let request = Request::post(uri)
                .header("host", "127.0.0.1:7700")
                .header("authorization", format!("Bearer {OWNER}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 16).await.unwrap();
            let answer: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            answer["token"].as_str().unwrap().to_string()
        }
    };
    let agent = token("/api/principals/agents", serde_json::json!({ "session_id": "s1", "agent_id": "a1" })).await;
    let phone = token("/api/principals/devices", serde_json::json!({ "name": "phone", "scopes": ["read_approvals"] })).await;
    let here = Some([127, 0, 0, 1]);
    assert_eq!(status(&app, Some(OWNER), here).await, StatusCode::OK);
    assert_eq!(status(&app, Some(OWNER), Some([10, 0, 0, 2])).await, StatusCode::FORBIDDEN);
    assert_eq!(status(&app, Some(OWNER), None).await, StatusCode::FORBIDDEN);
    assert_eq!(status(&app, None, here).await, StatusCode::UNAUTHORIZED);
    for other in [agent.as_str(), phone.as_str()] {
        assert_eq!(status(&app, Some(other), here).await, StatusCode::FORBIDDEN);
    }
}

async fn get_npu_budget(
    app: &axum::Router,
    query: &str,
    token: Option<&str>,
    peer: Option<[u8; 4]>,
) -> (StatusCode, serde_json::Value) {
    let uri = if query.is_empty() {
        "/api/phone-access/npu-budget".to_string()
    } else {
        format!("/api/phone-access/npu-budget?{query}")
    };
    let mut request = Request::get(&uri).header("host", "127.0.0.1:7700");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let mut request = request.body(Body::empty()).unwrap();
    if let Some(peer) = peer {
        let peer = SocketAddr::from((peer, 5555));
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(peer));
    }
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, body)
}

/// What a phone would have to report; `more` follows it.
fn phone(more: &str) -> String {
    format!("thermal=nominal&battery_percent=100&charging=false&{more}")
}

#[tokio::test]
async fn npu_budget_assumes_no_battery_or_temperature() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(app_state(dir.path()));
    for query in [
        "",
        "battery_percent=100&charging=false",
        "thermal=nominal&charging=false",
        "thermal=nominal&battery_percent=100",
    ] {
        let (status, body) =
            get_npu_budget(&app, query, Some(OWNER), Some([127, 0, 0, 1])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert!(body["decision"].is_null(), "{query}: {body}");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains("are needed"), "{query}: {error}");
    }
}

#[tokio::test]
async fn npu_budget_says_its_inputs_came_from_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(app_state(dir.path()));
    let (status, body) =
        get_npu_budget(&app, &phone(""), Some(OWNER), Some([127, 0, 0, 1])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["inputs"]["source"], "request");
    assert_eq!(body["inputs"]["measured"], false);
    assert_eq!(body["inputs"]["thermal"], "Nominal");
    assert_eq!(body["inputs"]["battery_percent"], 100);
    assert_eq!(body["inputs"]["charging"], false);
    assert_eq!(body["inputs"]["requested_window_tokens"], 8192);
    assert_eq!(body["read_only"], true);
    assert_eq!(body["gateway_local_only"], false);
    assert_eq!(body["decision"]["admitted"], true);
    assert_eq!(body["decision"]["effective_window_tokens"], 8192);
    assert_eq!(body["decision"]["throttle_reason"], "None");
    assert!(body["provider_check"].is_null());
}

#[tokio::test]
async fn npu_budget_rejects_non_loopback_and_unauth() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(app_state(dir.path()));
    let (status, _) = get_npu_budget(&app, "", Some(OWNER), Some([10, 0, 0, 2])).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = get_npu_budget(&app, "", Some(OWNER), None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = get_npu_budget(&app, "", None, Some([127, 0, 0, 1])).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Even with invalid query params, non-loopback gets 403.
    let (status, _) =
        get_npu_budget(&app, "thermal=bogus", Some(OWNER), Some([10, 0, 0, 2])).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn npu_budget_rejects_invalid_query_params() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(app_state(dir.path()));
    let here = Some([127, 0, 0, 1]);
    for query in [
        "thermal=melting&battery_percent=100&charging=false".to_string(),
        "thermal=nominal&battery_percent=101&charging=false".to_string(),
        phone("requested_window_tokens=0"),
        phone("requested_window_tokens=10000001"),
        phone("unknown_param=1"),
        phone("provider="),
        phone("provider=%00ollama"),
        phone("provider=%E2%80%8Bollama"),
        phone(&format!("provider={}", "a".repeat(65))),
    ] {
        let (status, body) = get_npu_budget(&app, &query, Some(OWNER), here).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        let error = body["error"].as_str().unwrap();
        // Refused for the value itself, not for something left out.
        assert!(!error.contains("are needed"), "{query}: {error}");
    }
}

#[tokio::test]
async fn npu_budget_persisted_airplane_mode_overrides_query_params() {
    let dir = tempfile::tempdir().unwrap();
    let state = app_state(dir.path());
    state
        .db
        .set_setting(
            crate::privacy::AIRPLANE_SETTING_KEY,
            &serde_json::json!({ "enabled": true }),
            true,
        )
        .unwrap();
    let app = crate::api::build_router(state);
    let (status, body) = get_npu_budget(
        &app,
        &phone("airplane_mode=false&allow_cloud_fallback=true"),
        Some(OWNER),
        Some([127, 0, 0, 1]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["decision"]["airplane_mode"], true);
    assert_eq!(body["decision"]["cloud_fallback_allowed"], false);
}

#[tokio::test]
async fn npu_budget_rejects_agent_and_phone_tokens_on_loopback() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(app_state(dir.path()));
    let issue_token = |uri: &'static str, body: serde_json::Value| {
        let app = app.clone();
        async move {
            let request = Request::post(uri)
                .header("host", "127.0.0.1:7700")
                .header("authorization", format!("Bearer {OWNER}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap();
            let response = app.oneshot(request).await.unwrap();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
                .await
                .unwrap();
            let answer: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            answer["token"].as_str().unwrap().to_string()
        }
    };
    let agent = issue_token(
        "/api/principals/agents",
        serde_json::json!({ "session_id": "s1", "agent_id": "a1" }),
    )
    .await;
    let phone = issue_token(
        "/api/principals/devices",
        serde_json::json!({ "name": "phone", "scopes": ["read_approvals"] }),
    )
    .await;
    let here = Some([127, 0, 0, 1]);
    for other in [agent.as_str(), phone.as_str()] {
        let (status, _) = get_npu_budget(&app, "", Some(other), here).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn npu_budget_airplane_mode_checks_provider() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(app_state(dir.path()));
    let here = Some([127, 0, 0, 1]);

    let (status, body) =
        get_npu_budget(&app, &phone("airplane_mode=true&provider=openai"), Some(OWNER), here).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["decision"]["airplane_mode"], true);
    assert_eq!(body["decision"]["cloud_fallback_allowed"], false);
    assert_eq!(body["provider_check"]["provider"], "openai");
    assert_eq!(body["provider_check"]["accepted"], false);
    assert!(body["provider_check"]["reason"].is_string());

    let (status, body) =
        get_npu_budget(&app, &phone("airplane_mode=true&provider=ollama"), Some(OWNER), here).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["provider_check"]["provider"], "ollama");
    assert_eq!(body["provider_check"]["accepted"], true);
    assert!(body["provider_check"]["reason"].is_null());
}

#[tokio::test]
async fn npu_budget_critical_thermal_rejects_admission() {
    let dir = tempfile::tempdir().unwrap();
    let app = crate::api::build_router(app_state(dir.path()));
    let hot = "thermal=Critical&battery_percent=100&charging=true";
    let (status, body) = get_npu_budget(&app, hot, Some(OWNER), Some([127, 0, 0, 1])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["decision"]["admitted"], false);
    assert_eq!(body["decision"]["throttle_reason"], "ThermalCritical");
}

#[tokio::test]
async fn npu_budget_gateway_local_only_lock_disables_cloud_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let state = app_state(dir.path());
    state
        .db
        .set_setting(
            crate::privacy::LOCK_SETTING_KEY,
            &serde_json::json!({ "enabled": true }),
            true,
        )
        .unwrap();
    let app = crate::api::build_router(state);
    let (status, body) = get_npu_budget(
        &app,
        &phone("allow_cloud_fallback=true"),
        Some(OWNER),
        Some([127, 0, 0, 1]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["gateway_local_only"], true);
    assert_eq!(body["decision"]["cloud_fallback_allowed"], false);
}
