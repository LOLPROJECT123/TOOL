//! What a bot's state says after a turn. Loopback only: the "model" is a
//! local mock; no real provider is called.
use super::*;
use axum::body::Body;
use axum::http::Request;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";

struct Env {
    _dir: tempfile::TempDir,
    state: AppState,
    app: Router,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
    vault.set_key("openai", "sk-test-not-real".into());
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault,
        warm_pool: WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: FleetState::default(),
        agents: AgentState::default(),
        messaging: MessagingState::default(),
        blackboard: BlackboardState::default(),
        offline: OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    Env { _dir: dir, app: build_router(state.clone()), state }
}

fn request(method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"))
        .header("content-type", "application/json")
        .body(body.map(|v| Body::from(v.to_string())).unwrap_or_else(Body::empty))
        .unwrap()
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let res = app.clone().oneshot(request(method, uri, body)).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 22).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A bot whose model is a loopback mock that answers `status` to every chat
/// request, or never answers (`None`). The receiver hears each request.
async fn bot(e: &Env, model: &str, status: Option<u16>) -> (String, tokio::sync::mpsc::UnboundedReceiver<()>) {
    use tokio::io::AsyncWriteExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
    let (heard, hear) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut held = Vec::new();
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let _ = sock.read(&mut [0u8; 8192]).await;
            let _ = heard.send(());
            match status {
                Some(code) => {
                    let reply = format!("HTTP/1.1 {code} Error\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
                    let _ = sock.write_all(reply.as_bytes()).await;
                }
                None => held.push(sock),
            }
        }
    });
    crate::providers::set_test_base_url(model, Some(base));
    crate::spend::prices::upsert(
        &e.state.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: 1.0,
            output_per_m: 2.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
    let made = e
        .state
        .superbot
        .create_bot("Helper", "Helps", None, None, None, Some("openai"), Some(model), None)
        .unwrap();
    (made.id, hear)
}

async fn shown(e: &Env, id: &str) -> (String, String, String) {
    let (_, list) = call(&e.app, "GET", "/api/agents/lifecycle", None).await;
    let agent = list["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["agent_id"] == id)
        .expect("the bot is listed")
        .clone();
    let state = serde_json::to_string(&agent["state"]).unwrap().to_lowercase().replace('"', "");
    let status = e.state.superbot.get_bot(id).unwrap().unwrap().status;
    (state, agent["detail"].as_str().unwrap().to_string(), status)
}

#[tokio::test]
async fn an_empty_agent_list_is_shown_as_empty() {
    let e = env();
    let (status, list) = call(&e.app, "GET", "/api/agents/lifecycle", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["agents"], json!([]));
    assert_eq!((&list["blocked_count"], &list["done_count"]), (&json!(0), &json!(0)));
}

#[tokio::test]
async fn a_long_message_is_cut_by_characters() {
    // A character that lies across byte 60: accented, emoji, combined.
    let cases = [
        ("bot-turn-accent", format!("{}é and more", "a".repeat(59))),
        ("bot-turn-emoji", format!("{}🙂 and more", "a".repeat(58))),
        ("bot-turn-combined", format!("{}e\u{301} and more", "a".repeat(59))),
    ];
    for (model, content) in cases {
        let e = env();
        let (id, mut heard) = bot(&e, model, None).await;
        let uri = format!("/api/bots/{id}/messages");
        let turn = tokio::spawn(e.app.clone().oneshot(request("POST", &uri, Some(json!({ "content": content })))));
        tokio::time::timeout(Duration::from_secs(20), heard.recv()).await.expect("the turn reaches the model");
        let (state, detail, status) = shown(&e, &id).await;
        assert_eq!((state.as_str(), status.as_str()), ("working", "working"));
        assert_eq!(detail, format!("Handling: {}", content.chars().take(60).collect::<String>()));
        turn.abort();
    }
}

#[tokio::test]
async fn a_finished_turn_shows_as_done() {
    let e = env();
    let (id, _heard) = bot(&e, "bot-turn-done", None).await;
    let uri = format!("/api/bots/{id}/messages");
    let (status, _) = call(&e.app, "POST", &uri, Some(json!({ "content": "hello", "simulate_only": true }))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(shown(&e, &id).await, ("done".into(), "Replied cleanly".into(), "done".into()));
}

#[tokio::test]
async fn a_turn_paused_for_the_owner_shows_as_blocked() {
    let e = env();
    let (id, _heard) = bot(&e, "bot-turn-paused", None).await;
    let (status, reply) = call(
        &e.app,
        "POST",
        &format!("/api/bots/{id}/messages"),
        Some(json!({ "content": "Log in with password hunter2" })),
    )
    .await;
    assert_eq!((status, &reply["blocked"]), (StatusCode::OK, &json!(true)));
    assert_eq!(shown(&e, &id).await, ("blocked".into(), WAITING_FOR_OWNER.into(), "blocked".into()));
}

#[tokio::test]
async fn a_failed_turn_shows_as_idle_without_the_message_or_the_provider_text() {
    let e = env();
    let (id, _heard) = bot(&e, "bot-turn-failed", Some(400)).await;
    let (status, _) = call(
        &e.app,
        "POST",
        &format!("/api/bots/{id}/messages"),
        Some(json!({ "content": "PRIVATEWORDS please" })),
    )
    .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(shown(&e, &id).await, ("idle".into(), TURN_FAILED.into(), "idle".into()));
}

#[tokio::test]
async fn a_turn_given_up_on_is_not_left_working() {
    let e = env();
    let (id, mut heard) = bot(&e, "bot-turn-dropped", None).await;
    let uri = format!("/api/bots/{id}/messages");
    let turn = tokio::spawn(e.app.clone().oneshot(request("POST", &uri, Some(json!({ "content": "PRIVATEWORDS" })))));
    tokio::time::timeout(Duration::from_secs(20), heard.recv()).await.expect("the turn reaches the model");
    turn.abort();
    assert!(turn.await.unwrap_err().is_cancelled());
    assert_eq!(shown(&e, &id).await, ("idle".into(), TURN_UNFINISHED.into(), "idle".into()));
}

#[tokio::test]
async fn a_turn_that_crashes_is_not_left_working() {
    let e = env();
    let (id, _heard) = bot(&e, "bot-turn-crash", None).await;
    let held = BotTurn { state: e.state.clone(), id: id.clone(), name: "Helper".into(), settled: false };
    let crashed = tokio::spawn(async move {
        let _held = held;
        panic!("made-up crash");
    });
    assert!(crashed.await.unwrap_err().is_panic());
    assert_eq!(shown(&e, &id).await, ("idle".into(), TURN_UNFINISHED.into(), "idle".into()));
}

/// The same data as a gateway that has just started sees it.
fn restarted(e: &Env) -> AppState {
    let mut state = e.state.clone();
    state.durable = crate::durable::DurableStore::open(&state.config.db_path).unwrap();
    state
}

#[tokio::test]
async fn a_turn_cut_off_by_a_restart_is_idle_at_the_next_start() {
    let e = env();
    let (id, mut heard) = bot(&e, "bot-turn-restart", None).await;
    let uri = format!("/api/bots/{id}/messages");
    let turn = tokio::spawn(e.app.clone().oneshot(request("POST", &uri, Some(json!({ "content": "hello" })))));
    tokio::time::timeout(Duration::from_secs(20), heard.recv()).await.expect("the turn reaches the model");

    let state = restarted(&e);
    settle_turns_cut_off_by_restart(&state);
    let after = Env { _dir: tempfile::tempdir().unwrap(), app: build_router(state.clone()), state };
    assert_eq!(shown(&after, &id).await, ("idle".into(), TURN_RESTARTED.into(), "idle".into()));
    turn.abort();
}

#[tokio::test]
async fn a_working_set_from_outside_survives_a_restart() {
    let e = env();
    let (id, _heard) = bot(&e, "bot-turn-outside", None).await;
    // After a turn of this gateway's own has ended, too.
    let uri = format!("/api/bots/{id}/messages");
    call(&e.app, "POST", &uri, Some(json!({ "content": "hello", "simulate_only": true }))).await;
    let (status, _) = call(&e.app, "POST", &format!("/api/bots/{id}/config"), Some(json!({ "status": "working" }))).await;
    assert_eq!(status, StatusCode::OK);

    let state = restarted(&e);
    settle_turns_cut_off_by_restart(&state);
    assert_eq!(state.superbot.get_bot(&id).unwrap().unwrap().status, "working");
    assert!(state.durable.lifecycles.read().unwrap().is_empty());
}
