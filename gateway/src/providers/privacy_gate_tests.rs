//! Where each privacy level lets a message go, through both send points of
//! the provider layer and through the routes that reach them. Every model here
//! is a stand-in on this computer, and a stand-in counts the connections it
//! accepts, not only the chat requests.

use super::*;
use crate::model_picker::choose::{privacy_allows, Badge, Entry, Field, Fit, Group};
use crate::spend::Permit;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::RwLock;

const LEVELS: [&str; 4] = ["local_only", "fleet", "self_hosted", "api_ok"];
/// The levels that allow this computer only.
const HERE_ONLY: [&str; 2] = ["local_only", "fleet"];
const SENTENCE: &str = "messages only go to";

// ---- stand-ins -----------------------------------------------------------------

struct StandIn {
    port: u16,
    accepted: Arc<AtomicUsize>,
}

impl StandIn {
    fn accepted(&self) -> usize {
        self.accepted.load(Ordering::SeqCst)
    }
    fn url(&self, host: &str) -> String {
        format!("http://{host}:{}/v1", self.port)
    }
}

/// Answers on `bind`. A question about a model gets `{}`; a chat gets a reply,
/// or a 307 to `redirect`. `None`: nothing can listen on `bind` here.
async fn try_stand_in(bind: &str, redirect: Option<String>) -> Option<StandIn> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind(bind).await.ok()?;
    let port = listener.local_addr().unwrap().port();
    let accepted = Arc::new(AtomicUsize::new(0));
    let count = accepted.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            let redirect = redirect.clone();
            tokio::spawn(async move {
                let (mut got, mut buf) = (Vec::new(), [0u8; 8192]);
                loop {
                    let Ok(n @ 1..) = socket.read(&mut buf).await else { return };
                    got.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&got);
                    let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                    let length = head
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:")?.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
                let about_a_model = got.starts_with(b"POST /api/") || got.starts_with(b"GET /api/");
                let reply = match redirect {
                    Some(to) if !about_a_model => format!(
                        "HTTP/1.1 307 Temporary Redirect\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    ),
                    _ => {
                        let body = if about_a_model {
                            "{}"
                        } else {
                            r#"{"choices":[{"message":{"content":"hi"}}],"usage":{"prompt_tokens":2,"completion_tokens":1}}"#
                        };
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        )
                    }
                };
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    Some(StandIn { port, accepted })
}

async fn stand_in() -> StandIn {
    try_stand_in("127.0.0.1:0", None).await.expect("IPv4 loopback")
}

/// A `.local` name that answers with this computer, where the stand-in is.
fn network_name(name: &str) -> String {
    net::test_names::set(name, &[&["127.0.0.1"]]);
    name.to_string()
}

// ---- requests ------------------------------------------------------------------

fn request(provider: &str, model: &str, endpoint: Option<String>, class: &str) -> GenerationRequest {
    GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint,
        privacy_class: class.into(),
        explanation_level: "Standard".into(),
        messages: vec![ChatMessage { role: "user".into(), content: "PRIVATE-WORDS".into() }],
        temperature: 0.0,
        max_tokens: 16,
        context_limit: 8192,
    }
}

struct Outcome {
    error: Option<String>,
    sent: bool,
}

impl Outcome {
    fn refused(&self) -> bool {
        self.error.as_deref().is_some_and(|e| e.contains(SENTENCE))
    }
}

async fn attempt(req: &GenerationRequest, streamed: bool) -> Outcome {
    let permit = Permit::unmetered_for_test(req);
    let error = if streamed {
        match start_local_stream(req, &permit).await {
            LocalStreamStart::Sent { .. } => None,
            LocalStreamStart::Blocked(message) => Some(message),
            LocalStreamStart::Failed(e) => Some(e.to_string()),
        }
    } else {
        let vault = SecretVault::with_backend(Arc::new(keychain::MemoryFallbackKeychain::default()));
        vault.set_key("openai", "sk-test-not-real".into());
        vault.set_key("openai_compat", "sk-test-not-real".into());
        generate_completion(req, &permit, &vault, true, 0.0).await.err().map(|e| e.to_string())
    };
    if let Some(e) = &error {
        assert!(!e.contains("Blocked by privacy policy"), "{e}");
    }
    Outcome { error, sent: permit.was_sent() }
}

/// Every address of the matrix, with the provider that would use it.
fn pairs(local_name: &str) -> Vec<(&'static str, Option<String>)> {
    let engine = |host: &str| ("ollama", Some(format!("http://{host}:9/v1")));
    let mut pairs: Vec<_> = [
        "127.0.0.1", "[::1]", "localhost", "x.localhost", "[::ffff:127.0.0.1]", local_name, "192.168.1.50", "10.0.0.5",
        "172.17.0.1", "[fd00::5]", "100.64.0.9", "203.0.113.7", "nas", "0.0.0.0", "169.254.169.254", "[fe80::1]",
    ]
    .into_iter()
    .map(engine)
    .collect();
    pairs.push(("openai_compat", Some("http://127.0.0.1:9/v1".into())));
    pairs.push(("claude", None));
    pairs
}

// ---- the matrix ----------------------------------------------------------------

#[tokio::test]
async fn this_computer_is_sent_to_at_every_level() {
    let engine = stand_in().await;
    for class in LEVELS {
        for streamed in [false, true] {
            for host in ["127.0.0.1", "localhost", "x.localhost"] {
                let before = engine.accepted();
                let got = attempt(&request("ollama", "m", Some(engine.url(host)), class), streamed).await;
                assert_eq!(got.error, None, "{class} {host} streamed={streamed}");
                assert!(got.sent && engine.accepted() > before, "{class} {host}");
            }
            // Nothing need listen there: the level does not refuse it.
            let url = engine.url("[::ffff:127.0.0.1]");
            let got = attempt(&request("ollama", "m", Some(url), class), streamed).await;
            assert!(!got.refused(), "{class}: {:?}", got.error);
        }
    }
    match try_stand_in("[::1]:0", None).await {
        Some(v6) => {
            for class in LEVELS {
                for streamed in [false, true] {
                    for host in ["[::1]", "localhost"] {
                        let got = attempt(&request("ollama", "m", Some(v6.url(host)), class), streamed).await;
                        assert_eq!(got.error, None, "{class} {host} streamed={streamed}");
                    }
                }
            }
        }
        None => eprintln!("SKIPPED: no IPv6 loopback on this machine"),
    }
}

#[tokio::test]
async fn a_local_name_on_the_network_needs_a_level_that_allows_the_network() {
    let engine = stand_in().await;
    for class in LEVELS {
        for streamed in [false, true] {
            let host = network_name(&format!("pg-lan-{class}-{streamed}.local"));
            let before = engine.accepted();
            let got = attempt(&request("ollama", "m", Some(engine.url(&host)), class), streamed).await;
            if HERE_ONLY.contains(&class) {
                assert!(got.refused(), "{class}: {:?}", got.error);
                assert!(!got.sent);
                assert_eq!(engine.accepted(), before, "{class} streamed={streamed}");
                assert_eq!(net::test_names::look_ups(&host), 0, "{class}: nothing is looked up");
            } else {
                assert_eq!(got.error, None, "{class} streamed={streamed}");
                assert!(engine.accepted() > before, "{class}");
            }
        }
    }
}

#[tokio::test]
async fn network_addresses_are_refused_where_only_this_computer_is_allowed() {
    for class in HERE_ONLY {
        for streamed in [false, true] {
            for host in ["192.168.1.50", "10.0.0.5", "172.17.0.1", "[fd00::5]", "100.64.0.9"] {
                // A broken check would try these addresses (port 9) on the network.
                let url = format!("http://{host}:9/v1");
                let got = attempt(&request("ollama", "m", Some(url), class), streamed).await;
                assert!(got.refused(), "{class} {host}: {:?}", got.error);
                assert!(got.error.unwrap().contains("is on your network"));
                assert!(!got.sent, "{class} {host}");
            }
        }
    }
}

#[tokio::test]
async fn the_internet_needs_outside_providers_to_be_allowed() {
    let engine = stand_in().await;
    for class in LEVELS {
        let allowed = class == "api_ok";
        for streamed in [false, true] {
            // A name that counts as the internet, answered by the stand-in.
            let name = format!("pg-net-{class}-{streamed}.example");
            net::test_names::set(&name, &[&["127.0.0.1"]]);
            let before = engine.accepted();
            let got = attempt(&request("ollama", "m", Some(engine.url(&name)), class), streamed).await;
            assert_eq!(got.refused(), !allowed, "{class}: {:?}", got.error);
            assert_eq!(engine.accepted() > before, allowed, "{class} streamed={streamed}");
            // A public address. Where it is allowed, nothing is tried from a test.
            if !allowed {
                let url = "http://203.0.113.7:9/v1".to_string();
                let got = attempt(&request("ollama", "m", Some(url), class), streamed).await;
                assert!(got.refused() && !got.sent, "{class}: {:?}", got.error);
            }
        }
        // A paid provider, with a stand-in in its place.
        let model = format!("pg-paid-{class}");
        set_test_base_url(&model, Some(engine.url("127.0.0.1")));
        let before = engine.accepted();
        let got = attempt(&request("openai", &model, None, class), false).await;
        assert_eq!(got.refused(), !allowed, "{class}: {:?}", got.error);
        assert_eq!(got.sent, allowed, "{class}");
        assert_eq!(engine.accepted() > before, allowed, "{class}");
    }
}

#[tokio::test]
async fn a_custom_server_on_this_computer_is_not_used_where_only_local_engines_are() {
    let server = stand_in().await;
    for class in LEVELS {
        let before = server.accepted();
        let got = attempt(&request("openai_compat", "m", Some(server.url("127.0.0.1")), class), false).await;
        if HERE_ONLY.contains(&class) {
            assert!(got.refused(), "{class}: {:?}", got.error);
            assert!(got.error.unwrap().contains("custom server"));
            assert_eq!(server.accepted(), before, "{class}");
        } else {
            assert_eq!(got.error, None, "{class}");
            assert!(server.accepted() > before, "{class}");
        }
    }
}

#[tokio::test]
async fn an_address_no_level_sends_to_is_refused_with_a_message_about_the_address() {
    for class in LEVELS {
        for streamed in [false, true] {
            for host in ["0.0.0.0", "169.254.169.254", "[fe80::1]"] {
                let url = format!("http://{host}:9/v1");
                let req = request("ollama", "m", Some(url), class);
                assert!(privacy_refusal(&req).is_none(), "{class} {host}");
                let got = attempt(&req, streamed).await;
                let error = got.error.expect("refused");
                assert!(!got.sent && !error.contains(SENTENCE) && !error.contains("on the internet"), "{error}");
                assert!(error.contains("Blocked: endpoint host"), "{error}");
                assert_eq!(error.contains("Use 127.0.0.1 instead."), host == "0.0.0.0", "{error}");
            }
        }
    }
}

/// Runs itself again with the variable set, so no other test sees it.
#[test]
fn an_engine_address_from_the_environment_is_judged_before_anything_is_sent() {
    const NAME: &str =
        "providers::privacy_gate_tests::an_engine_address_from_the_environment_is_judged_before_anything_is_sent";
    if std::env::var("HARNESS_TEST_BASALT_CHILD").is_ok() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(async {
            for class in HERE_ONLY {
                for streamed in [false, true] {
                    let got = attempt(&request("basalt", "m", None, class), streamed).await;
                    assert!(got.refused() && !got.sent, "{class}: {:?}", got.error);
                }
            }
        });
        return;
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", NAME])
        .env("HARNESS_TEST_BASALT_CHILD", "1")
        .env("BASALT_ENDPOINT", "http://192.168.1.50:9/v1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(out.status.success() && text.contains("1 passed"), "{text}");
}

#[tokio::test]
async fn the_lock_holds_whatever_the_request_says() {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::Database::open(&dir.path().join("lock.db")).unwrap();
    db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
    let class = crate::privacy::effective(&db, &["api_ok"]);
    let engine = stand_in().await;
    let host = network_name("pg-locked.local");
    set_test_base_url("pg-paid-locked", Some(engine.url("127.0.0.1")));
    let mut refused = vec![
        request("ollama", "m", Some(engine.url(&host)), &class),
        request("openai", "pg-paid-locked", None, &class),
        request("openai_compat", "m", Some(engine.url("127.0.0.1")), &class),
    ];
    for address in ["192.168.1.50", "[fd00::5]", "100.64.0.9", "203.0.113.7", "nas"] {
        refused.push(request("ollama", "m", Some(format!("http://{address}:9/v1")), &class));
    }
    for req in &refused {
        let got = attempt(req, false).await;
        assert!(got.refused() && !got.sent, "{:?}: {:?}", req.endpoint, got.error);
        // These permits have no store to read a switch from.
        assert!(got.error.unwrap().starts_with("This request is set to Local Only"));
    }
    assert_eq!(engine.accepted(), 0);
    let got = attempt(&request("ollama", "m", Some(engine.url("localhost")), &class), false).await;
    assert_eq!(got.error, None);
}

// ---- one answer everywhere -------------------------------------------------------

/// A picker entry for `provider` at `endpoint`, as the list builds one.
fn entry(provider: &str, endpoint: Option<String>) -> Entry {
    let destination = destination(provider, endpoint.as_deref());
    let group = match destination {
        Destination::InProcess | Destination::ThisComputer => Group::Device,
        Destination::LocalNetwork | Destination::Internet => Group::Api,
    };
    Entry {
        provider: provider.into(),
        model_id: "m".into(),
        hosted: false,
        split_unknown: false,
        aka: Vec::new(),
        endpoint,
        name: "m".into(),
        group,
        device: String::new(),
        destination,
        disk_gb: Field::unknown(),
        quant: Field::unknown(),
        declared_ctx: Field::unknown(),
        loaded_ctx: Field::unknown(),
        loaded: Field::unknown(),
        licence: Field::unknown(),
        tok_per_sec: Field::unknown(),
        capabilities: Field::unknown(),
        fit: Fit { badge: Badge::Unknown, reason: String::new(), sum: None },
        memory_gb: Field::unknown(),
        file_check: None,
        running: false,
        paid: destination.is_paid(),
        price: None,
        not_for_chat: None,
        refusals_removed: None,
        suggested_ctx: None,
        basis: None,
    }
}

#[tokio::test]
async fn the_picker_and_the_route_agree_with_the_provider_layer() {
    let name = network_name("pg-agree.local");
    for (provider, endpoint) in pairs(&name) {
        for class in LEVELS {
            let offered = privacy_allows(class, &entry(provider, endpoint.clone()));
            let refused = privacy_refusal_for(class, provider, endpoint.as_deref()).is_some();
            assert_eq!(offered, !refused, "{class} {provider} {endpoint:?}");
        }
        if let Some(address) = &endpoint {
            let route = net::route(address).await.unwrap();
            assert_eq!(route.reach(), destination(provider, Some(address)), "{address}");
        }
    }
    // A model of another device is left out where only this computer is allowed.
    let mut other = entry("ollama", None);
    other.group = Group::Fleet;
    for class in LEVELS {
        assert_eq!(privacy_allows(class, &other), !HERE_ONLY.contains(&class), "{class}");
    }
}

#[tokio::test]
async fn a_localhost_name_is_pinned_to_loopback_without_a_look_up() {
    net::test_names::set("pg-pin.localhost", &[&["192.168.1.9"]]);
    let route = net::route("http://pg-pin.localhost:11434/v1").await.unwrap();
    let loopback: [std::net::IpAddr; 2] = ["127.0.0.1".parse().unwrap(), "::1".parse().unwrap()];
    assert_eq!(route.pinned(), loopback);
    assert_eq!(route.reach(), Destination::ThisComputer);
    assert_eq!(net::test_names::look_ups("pg-pin.localhost"), 0);
}

#[tokio::test]
async fn a_redirect_from_this_computer_is_not_followed_at_any_level() {
    let second = stand_in().await;
    let to = format!("{}/chat/completions", second.url("127.0.0.1"));
    let first = try_stand_in("127.0.0.1:0", Some(to)).await.expect("IPv4 loopback");
    for class in LEVELS {
        for streamed in [false, true] {
            let got = attempt(&request("ollama", "m", Some(first.url("127.0.0.1")), class), streamed).await;
            assert!(got.error.expect("a redirect is not an answer").contains("redirect"), "{class}");
        }
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(second.accepted(), 0);
}

#[test]
fn small_job_models_are_on_this_computer() {
    let dir = tempfile::tempdir().unwrap();
    let db = crate::db::Database::open(&dir.path().join("slots.db")).unwrap();
    for (slot, feature) in [("improve", "Improve prompt"), ("decide", "The decision helper")] {
        for address in ["http://192.168.1.20:8080/v1", "http://my-mac.local:8080/v1", "http://100.64.0.1:8080/v1"] {
            let saved = crate::spend::slots::set(&db, slot, "llamacpp", "q", Some(address), "owner");
            assert!(saved.expect_err(address).contains("is not on this computer"));
            let used = crate::spend::slots::local_only_target_for(feature, "llamacpp", Some(address));
            assert!(used.is_err(), "a stored address is refused when used: {address}");
        }
        for address in ["http://127.0.0.1:8080/v1", "http://localhost:8080/v1", "http://[::1]:8080/v1"] {
            crate::spend::slots::set(&db, slot, "llamacpp", "q", Some(address), "owner").expect(address);
        }
    }
}

// ---- through the routes -------------------------------------------------------------

const ROOT: &str = "rootGATEtoken0123456789abcdef0123456789ab";

struct Env {
    _dir: tempfile::TempDir,
    state: crate::api::AppState,
    app: Router,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = SecretVault::with_backend(Arc::new(keychain::MemoryFallbackKeychain::default()));
    vault.set_key("openai", "sk-test-not-real".into());
    let state = crate::api::AppState {
        db: crate::db::Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault,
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
    Env { _dir: dir, app: crate::api::build_router(state.clone()), state }
}

async fn call(e: &Env, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    use tower::ServiceExt;
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {ROOT}"));
    let request = match body {
        Some(v) => builder.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = e.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 16 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

/// A paid model with a price, so that only the privacy level decides.
fn paid_model(e: &Env, model: &str, stand_in: &StandIn) {
    set_test_base_url(model, Some(stand_in.url("127.0.0.1")));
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
}

fn count(e: &Env, sql: &str) -> i64 {
    e.state.db.with_conn(|c| Ok(c.query_row(sql, [], |r| r.get::<_, i64>(0))?)).unwrap()
}

fn chat(e: &Env, class: &str, model: &str) -> String {
    e.state.db.create_session("c", class, model, "openai", "Auto", "Standard", "native").unwrap().id
}

/// An eval run asks again before each call: the lock turned on after the plan
/// was made stops it.
#[tokio::test]
async fn an_eval_run_asks_again_before_each_call() {
    use crate::benchmark::{plan, runner, store, CodeVerdict, Verifier};
    let e = env();
    let engine = stand_in().await;
    let host = network_name("pg-eval.local");
    let wanted: plan::RunRequest = serde_json::from_value(json!({ "provider": "llamacpp", "model_id": "fake-model",
        "endpoint": engine.url(&host), "privacy_class": "self_hosted", "a": {}, "b": { "temperature": 0.9 }, "trials": 1 }))
    .unwrap();
    let planned = plan::build(&e.state.db, &e.state.vault, &wanted).ok().expect("my own computers allows the network");
    let before = engine.accepted();
    let (status, _) = call(&e, "PUT", "/api/settings/local-only", Some(json!({ "enabled": true }))).await;
    assert_eq!(status, StatusCode::OK);
    let verifier: Verifier = Arc::new(|_, _| Box::pin(async { CodeVerdict::NotVerified }));
    let (id, job) = runner::launch(&e.state.db, &e.state.vault, planned, "owner", verifier).ok().expect("starts");
    job.await.unwrap();
    let run = store::get_run(&e.state.db, &id).unwrap().unwrap();
    assert_eq!(run.status, "stopped_privacy", "{:?}", run.message);
    assert_eq!(engine.accepted(), before);
}

/// Nothing sent, nothing kept back and nothing counted as used.
fn nothing_spent(e: &Env, paid: &StandIn) {
    assert_eq!(paid.accepted(), 0, "the paid stand-in was reached");
    assert_eq!(count(e, "SELECT COUNT(*) FROM spend_ledger WHERE status IN ('reserved', 'unconfirmed')"), 0);
    assert!(e.state.db.list_usage(None).unwrap().is_empty());
}

#[tokio::test]
async fn a_chat_message_is_refused_before_anything_is_reserved() {
    let e = env();
    let paid = stand_in().await;
    let model = "pg-route-chat";
    paid_model(&e, model, &paid);
    for class in ["fleet", "self_hosted"] {
        for tail in ["messages", "messages/stream"] {
            let session = chat(&e, class, model);
            let (status, body) = call(&e, "POST", &format!("/api/sessions/{session}/{tail}"), Some(json!({ "text": "hi" }))).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{class} {tail}: {body}");
            assert_eq!(body["privacy_refused"], json!({ "class": class, "destination": "internet" }), "{body}");
            assert!(body["error"].as_str().unwrap().contains(SENTENCE), "{body}");
            assert!(body.get("user_event").is_none(), "{body}");
            assert!(e.state.db.list_events_since(&session, 0).unwrap().is_empty(), "{class} {tail}: stored");
            assert_ne!(e.state.db.get_session(&session).unwrap().unwrap().status, "running");
        }
    }
    assert_eq!(count(&e, "SELECT COUNT(*) FROM spend_ledger"), 0);
    nothing_spent(&e, &paid);
}

/// A key store that counts how often a key is asked for.
struct CountingKeys(Arc<AtomicUsize>);

impl keychain::KeychainBackend for CountingKeys {
    fn label(&self) -> &'static str {
        "memory_only_fallback"
    }
    fn is_persistent(&self) -> bool {
        false
    }
    fn set_secret(&self, _: &str, _: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
    fn get_secret(&self, _: &str, account: &str) -> anyhow::Result<Option<String>> {
        if account == "claude" {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        Ok(Some("sk-test-not-real".into()))
    }
    fn delete_secret(&self, _: &str, _: &str) -> anyhow::Result<()> {
        Ok(())
    }
}

/// "My own computers" allows the network, but a vendor's key never goes to
/// an address on it: the address check stops that before the key is read.
#[tokio::test]
async fn a_vendor_name_at_a_network_address_is_refused() {
    let mut e = env();
    let reads = Arc::new(AtomicUsize::new(0));
    e.state.vault = SecretVault::with_backend(Arc::new(CountingKeys(reads.clone())));
    e.app = crate::api::build_router(e.state.clone());
    let stand_in = stand_in().await;
    let model = "pg-vendor-network";
    // Where a send would go in a test build, were the check missing.
    set_test_base_url(model, Some(stand_in.url("127.0.0.1")));
    let url = format!("https://{}:{}/v1", network_name("pg-vendor.local"), stand_in.port);

    let temp = json!({ "provider": "claude", "model_id": model, "endpoint": url, "privacy_class": "self_hosted",
                       "allow_paid": true, "messages": [{ "role": "user", "content": "hi" }] });
    let (status, body) = call(&e, "POST", "/api/temp-chat/reply", Some(temp)).await;
    assert_eq!((status, body["type"].as_str()), (StatusCode::BAD_GATEWAY, Some("model_refused")), "{body}");
    assert_eq!(body["sent"], false, "{body}");
    assert!(body["error"].as_str().unwrap().contains("local/private"), "{body}");

    for tail in ["messages", "messages/stream"] {
        let session = chat(&e, "self_hosted", model);
        let ask = json!({ "text": "hi", "provider": "claude", "model_id": model, "endpoint": url });
        // The streamed route answers with events, read to their end.
        let (_, body) = call(&e, "POST", &format!("/api/sessions/{session}/{tail}"), Some(ask)).await;
        assert!(body.to_string().contains("local/private"), "{tail}: {body}");
        assert!(e.state.db.list_events_since(&session, 0).unwrap().iter().all(|ev| ev.actor_kind != "assistant"), "{tail}");
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0, "the key was read");
    nothing_spent(&e, &stand_in);
}

#[tokio::test]
async fn queue_cascade_teams_eval_and_v1_keep_the_chats_level() {
    let e = env();
    let paid = stand_in().await;
    let model = "pg-route-rest";
    paid_model(&e, model, &paid);
    for class in ["fleet", "self_hosted"] {
        // The queue sends through the streamed chat route.
        let session = chat(&e, class, model);
        let item = json!({ "text": "hi", "client_key": format!("pg-{class}"), "provider": "openai", "model_id": model });
        let (status, body) = call(&e, "POST", &format!("/api/chat-queue/{session}/items"), Some(item)).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let mut waiting = Value::Null;
        for _ in 0..600 {
            let (_, view) = call(&e, "GET", &format!("/api/chat-queue/{session}"), None).await;
            waiting = view["items"][0].clone();
            if waiting["note"].is_string() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(waiting["note"].as_str().expect("the queue says why").contains(SENTENCE), "{class}: {waiting}");
        assert_eq!(waiting["text"], "hi", "back in the queue: {waiting}");
        assert!(e.state.db.list_events_since(&session, 0).unwrap().is_empty(), "{class}: stored");

        let cascade = json!({ "prompt": "p", "test_code": "", "fast_provider": "openai", "fast_model": model, "privacy_class": class });
        let (_, body) = call(&e, "POST", "/api/cascade/solve", Some(cascade)).await;
        assert!(body.to_string().contains(SENTENCE), "cascade {class}: {body}");

        let team = json!({ "task": "t", "strategy": "solo", "privacy_class": class,
            "participants": [{ "id": "p1", "display_name": "P1", "provider": "openai", "model_id": model,
                "role": "implementer", "muted": false }] });
        let (status, body) = call(&e, "POST", "/api/teams/run", Some(team)).await;
        assert!(!status.is_success() && body.to_string().contains(SENTENCE), "team {class}: {body}");

        let eval = json!({ "provider": "openai", "model_id": model, "privacy_class": class,
            "a": {}, "b": { "temperature": 0.9 } });
        let (status, body) = call(&e, "POST", "/api/benchmark/run", Some(eval)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "eval {class}: {body}");
        assert!(body.to_string().contains(SENTENCE), "eval {class}: {body}");

        let v1 = json!({ "model": model, "provider": "openai", "privacy_class": class,
            "messages": [{ "role": "user", "content": "hi" }] });
        let (status, body) = call(&e, "POST", "/v1/chat/completions", Some(v1)).await;
        assert!(!status.is_success() && body.to_string().contains(SENTENCE), "v1 {class}: {body}");
    }
    nothing_spent(&e, &paid);
}

#[tokio::test]
async fn bots_delegation_and_mentions_keep_the_lock() {
    let e = env();
    let paid = stand_in().await;
    let model = "pg-route-bot";
    paid_model(&e, model, &paid);
    let bot = |name: &str| {
        e.state.superbot.create_bot(name, "help", None, None, None, Some("openai"), Some(model), None).unwrap()
    };
    let (scout, helper) = (bot("Scout"), bot("Helper"));
    let (status, _) = call(&e, "PUT", "/api/settings/local-only", Some(json!({ "enabled": true }))).await;
    assert_eq!(status, StatusCode::OK);

    let (_, body) = call(&e, "POST", &format!("/api/bots/{}/messages", scout.id), Some(json!({ "content": "hi" }))).await;
    assert!(body.to_string().contains(SENTENCE), "bot chat: {body}");
    let task = json!({ "target_bot_id": helper.id, "task": "summarize" });
    let (_, body) = call(&e, "POST", &format!("/api/bots/{}/delegate", scout.id), Some(task)).await;
    assert!(body.to_string().contains(SENTENCE), "delegation: {body}");
    let mention = json!({ "content": "@Scout hello" });
    let (_, body) = call(&e, "POST", "/api/channels/general/messages", Some(mention)).await;
    assert!(body["agent_errors"].to_string().contains(SENTENCE), "mention: {body}");
    nothing_spent(&e, &paid);
}

#[tokio::test]
async fn side_questions_and_temporary_chats_keep_a_linked_devices_level() {
    let e = env();
    let engine = stand_in().await;

    let host = network_name("pg-side.local");
    let session = chat(&e, "fleet", "qwen3");
    e.state.db.append_event(&session, "user", "owner", "message", json!({ "text": "hello" }), false).unwrap();
    let ask = json!({ "session_id": session, "question": "what was said?", "provider": "ollama", "model_id": "qwen3",
        "endpoint": engine.url(&host) });
    let (_, body) = call(&e, "POST", "/api/btw/ask", Some(ask)).await;
    assert!(body.to_string().contains(SENTENCE), "side question: {body}");

    let host = network_name("pg-temp.local");
    let reply = json!({ "provider": "ollama", "model_id": "qwen3", "endpoint": engine.url(&host),
        "privacy_class": "fleet", "messages": [{ "role": "user", "content": "hi" }] });
    let (_, body) = call(&e, "POST", "/api/temp-chat/reply", Some(reply)).await;
    assert!(body.to_string().contains(SENTENCE), "temporary chat: {body}");

    assert_eq!(engine.accepted(), 0);
}
