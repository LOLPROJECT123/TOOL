//! Automatic per chat: the order at each effort level, the stored choice, and
//! resolve's promises (owner only, same filters, nothing kept of the message).

use super::choose::*;
use super::gather::{self, Engines};
use super::*;
use crate::principal::{self, Cap, DeviceScope, IssueAgent, IssueDevice, Principal};
use crate::providers::Destination;
use crate::router::TaskType;
use axum::{body::Body, http::Request};
use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";

// ---------- the order ----------

fn entry(model: &str) -> Entry {
    Entry {
        provider: "ollama".into(),
        model_id: model.into(),
        hosted: false,
        split_unknown: false,
        aka: Vec::new(),
        endpoint: None,
        name: model.into(),
        group: Group::Device,
        device: "This computer".into(),
        destination: Destination::ThisComputer,
        disk_gb: Field::unknown(),
        quant: Field::unknown(),
        declared_ctx: Field::unknown(),
        loaded_ctx: Field::unknown(),
        loaded: Field::unknown(),
        licence: Field::unknown(),
        tok_per_sec: Field::unknown(),
        capabilities: Field::unknown(),
        fit: Fit { badge: Badge::Fits, reason: "fits".into(), sum: None },
        memory_gb: Field::unknown(),
        file_check: None,
        running: true,
        paid: false,
        price: None,
        not_for_chat: None,
        refusals_removed: None,
        suggested_ctx: None,
        basis: None,
    }
}

fn sized(model: &str, gb: f64) -> Entry {
    let mut e = entry(model);
    e.disk_gb = Field::of(Source::Reported, Some(gb));
    e
}

fn fast(model: &str, speed: f64) -> Entry {
    let mut e = entry(model);
    e.tok_per_sec = Field::of(Source::Estimated, Some(speed));
    e
}

fn key(model: &str) -> Key {
    Key { provider: "ollama".into(), model_id: model.into(), hosted: false }
}

fn ranked(entries: &[Entry], task: TaskType, effort: Effort, passed: &[(&str, u32)], last: Option<&Key>) -> Choice {
    let results = passed.iter().map(|(m, n)| (("ollama".to_string(), m.to_string()), (*n, *n))).collect();
    let input = Input {
        entries,
        task,
        context_needed: 4096,
        privacy_class: "api_ok",
        allow_paid: false,
        results: &results,
        pin: None,
        pin_unchecked: None,
        default: None,
    };
    choose_for(&input, effort, last)
}

fn order(choice: &Choice) -> Vec<String> {
    choice.pick.iter().chain(choice.runners_up.iter().map(|r| &r.model)).map(|k| k.model_id.clone()).collect()
}

#[test]
fn low_effort_puts_the_fastest_known_speed_first() {
    let mut unmeasured = entry("a-unmeasured");
    unmeasured.loaded = Field::of(Source::Reported, Some(true));
    let list = vec![unmeasured, fast("b-slow", 5.0), fast("c-fast", 50.0)];
    let c = ranked(&list, TaskType::General, Effort::Low, &[], None);
    assert_eq!(order(&c), ["c-fast", "b-slow", "a-unmeasured"]);
    assert!(c.reasons[0].contains("known speed is compared first"), "{:?}", c.reasons);
    assert!(c.reasons.iter().any(|r| r.contains("(estimated)")), "{:?}", c.reasons);
}

#[test]
fn medium_and_auto_keep_the_usual_order() {
    let mut loaded = entry("z-loaded");
    loaded.loaded = Field::of(Source::Reported, Some(true));
    let list = vec![fast("b-fast", 50.0), loaded];
    for effort in [Effort::Medium, Effort::Auto] {
        let c = ranked(&list, TaskType::General, effort, &[], None);
        assert_eq!(order(&c), ["z-loaded", "b-fast"], "{:?}", effort);
    }
}

#[test]
fn high_and_max_put_code_tests_then_the_larger_model_first() {
    let list = vec![sized("a-small", 2.0), sized("b-large", 9.0), entry("c-unsized")];
    for effort in [Effort::High, Effort::Max] {
        let c = ranked(&list, TaskType::General, effort, &[("a-small", 3)], None);
        assert_eq!(order(&c), ["b-large", "a-small", "c-unsized"], "{:?}", effort);
        assert_eq!(c.reasons[0], "Larger model (estimate): its file is 9 GB (reported).");
        assert!(c.runners_up[0].why_not.contains("larger model (estimate)"), "{:?}", c.runners_up);

        let c = ranked(&list, TaskType::Coding, effort, &[("a-small", MIN_SAMPLES)], None);
        assert_eq!(c.pick.as_ref().unwrap().model_id, "a-small");
        assert!(!c.reasons.iter().any(|r| r.contains("Larger model")), "{:?}", c.reasons);
        let c = ranked(&list, TaskType::Coding, effort, &[("a-small", MIN_SAMPLES - 1)], None);
        assert_eq!(c.pick.unwrap().model_id, "b-large");
    }
}

#[test]
fn a_large_model_little_is_known_about_does_not_block_the_choice() {
    let mut large = sized("a-large", 20.0);
    large.fit.badge = Badge::Unknown;
    let list = vec![large, sized("b-fits", 5.0)];
    let current = key("a-large");
    for default in [None, Some(&current)] {
        let results = Default::default();
        let input = Input {
            entries: &list,
            task: TaskType::General,
            context_needed: 4096,
            privacy_class: "api_ok",
            allow_paid: false,
            results: &results,
            pin: None,
            pin_unchecked: None,
            default,
        };
        let c = choose_for(&input, Effort::High, None);
        assert_eq!((c.status, order(&c)), ("chosen", vec!["b-fits".to_string(), "a-large".to_string()]));
        assert_eq!(c.runners_up[0].why_not, "Not enough is known about it.");
    }
}

#[test]
fn a_model_that_passed_no_code_test_ranks_after_an_untried_one() {
    let list = vec![sized("a-failed", 9.0), sized("b-untried", 2.0)];
    let results = [(("ollama".to_string(), "a-failed".to_string()), (0, MIN_SAMPLES))].into_iter().collect();
    let input = Input {
        entries: &list,
        task: TaskType::Coding,
        context_needed: 4096,
        privacy_class: "api_ok",
        allow_paid: false,
        results: &results,
        pin: None,
        pin_unchecked: None,
        default: None,
    };
    for effort in [Effort::High, Effort::Max] {
        let c = choose_for(&input, effort, None);
        assert_eq!(order(&c), ["b-untried", "a-failed"], "{:?}", effort);
        assert_eq!(c.runners_up[0].why_not, "It passed none of its code tests here.");
    }
    // The usual order is as before: tried comes first.
    assert_eq!(choose_for(&input, Effort::Medium, None).pick.unwrap().model_id, "a-failed");
}

#[test]
fn a_kept_last_model_is_called_that() {
    let mut a = entry("a");
    a.fit.badge = Badge::Unknown;
    let c = ranked(&[a], TaskType::General, Effort::Medium, &[], Some(&key("a")));
    assert_eq!((c.status, c.reasons[0].as_str()), ("default", "The model this chat used last was kept."));
}

#[test]
fn a_high_stakes_task_counts_as_at_least_high() {
    for effort in [Effort::Low, Effort::Medium, Effort::Auto, Effort::High] {
        assert_eq!(effort.for_task(&TaskType::HighStakes), Effort::High);
        assert_eq!(effort.for_task(&TaskType::General), effort);
    }
    assert_eq!(Effort::Max.for_task(&TaskType::HighStakes), Effort::Max);
}

#[test]
fn equal_rank_keeps_the_last_model_and_a_better_one_replaces_it() {
    let list = vec![entry("a"), entry("b")];
    for effort in [Effort::Low, Effort::Medium, Effort::High, Effort::Max, Effort::Auto] {
        assert_eq!(order(&ranked(&list, TaskType::General, effort, &[], None)), ["a", "b"]);
        let c = ranked(&list, TaskType::General, effort, &[], Some(&key("b")));
        assert_eq!(order(&c), ["b", "a"], "{:?}", effort);
        assert!(c.runners_up[0].why_not.contains("keeps its last model"), "{:?}", c.runners_up);
    }
    let better = vec![fast("a", 9.0), entry("b")];
    let c = ranked(&better, TaskType::General, Effort::Medium, &[], Some(&key("b")));
    assert_eq!(c.pick.unwrap().model_id, "a");
}

#[test]
fn max_never_unlocks_a_paid_model() {
    let mut paid = sized("cloud", 100.0);
    paid.destination = Destination::Internet;
    paid.group = Group::Api;
    paid.paid = true;
    paid.price = Some(Price { input_per_m: 1.0, output_per_m: 1.0 });
    assert_eq!(ranked(&[paid], TaskType::General, Effort::Max, &[], None).pick, None);
}

// ---------- the routes ----------

fn state(dir: &Path, discovery: serde_json::Value) -> AppState {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.to_path_buf();
    cfg.db_path = dir.join("test.db");
    cfg.auth_token = ROOT.into();
    AppState {
        db: crate::db::Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::default(),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Arc::new(RwLock::new(Some(serde_json::from_value(discovery).unwrap()))),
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

/// A scan with no model files, and these API providers configured.
fn discovery(api: &[&str]) -> serde_json::Value {
    let field = |value: serde_json::Value| json!({"value": value, "source": "test", "confidence": "high", "timestamp": "t"});
    let providers: Vec<_> = api
        .iter()
        .map(|p| json!({"provider": p, "display_name": p, "configured": true, "auth_source": "test", "residency_label": ""}))
        .collect();
    json!({
        "detected_at": "t", "probe_duration_ms": 0,
        "os": field(json!({"family":"linux","name":"l","version":"1","kernel":"1","arch":"x86_64","is_wsl2":false,"recommended_channel":"","topology_note":""})),
        "cpu": field(json!({"brand":"c","physical_cores":4,"logical_cores":8,"simd_features":[],"recommended_decode_threads":4,"recommended_prefill_threads":8})),
        "memory": field(json!({"total_gb":16.0,"available_gb":8.0,"swap_total_gb":0.0,"swap_used_gb":0.0,"unified_memory":false,"usable_for_models_gb":8.0})),
        "gpus": field(json!([])),
        "storage": field(json!({"model_dir":"m","free_gb":100.0,"total_gb":200.0,"disk_kind":"SSD","est_read_gbps":3.0,"warning":null})),
        "runtimes": [], "local_models": [], "api_providers": providers,
        "recommendations": {"default_profile":"Balanced","selected_backend":"CPU","usable_compute_gb":8.0,"est_memory_bandwidth_gbps":50.0,"picks":[],"profiles":[],"summary_plain_language":""},
        "never_auto_changed": []
    })
}

const PATIENT: std::time::Duration = std::time::Duration::from_secs(60);

fn closed() -> Engines {
    Engines {
        ollama: "http://127.0.0.1:1".into(),
        llamacpp: "http://127.0.0.1:1".into(),
        host: None,
        file_deadline: PATIENT,
        probe_timeout: PATIENT,
        detail_deadline: PATIENT,
        build_client: gather::probe_client,
        free_ram_gb: || 16.0,
    }
}

/// A stand-in engine: what it has, what it has loaded, and all it was sent.
#[derive(Clone, Default)]
struct Stand {
    models: Arc<Mutex<Vec<&'static str>>>,
    loaded: Arc<Mutex<Vec<&'static str>>>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Stand {
    async fn start(models: &[&'static str]) -> (Stand, Engines) {
        let stand = Stand::default();
        *stand.models.lock().unwrap() = models.to_vec();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let root = format!("http://{}", listener.local_addr().unwrap());
        let served = stand.clone();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let stand = served.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    let head = String::from_utf8_lossy(&buf[..n]).to_string();
                    stand.seen.lock().unwrap().push(head.clone());
                    let listed = |names: &Mutex<Vec<&'static str>>| {
                        let models: Vec<_> =
                            names.lock().unwrap().iter().map(|m| json!({"name": m, "size": 1073741824u64})).collect();
                        json!({ "models": models }).to_string()
                    };
                    let (status, body) = if head.starts_with("GET /api/tags") {
                        ("200 OK", listed(&stand.models))
                    } else if head.starts_with("GET /api/ps") {
                        ("200 OK", listed(&stand.loaded))
                    } else if head.starts_with("POST /api/show") {
                        let show = json!({"model_info":{"llama.block_count":10,"llama.attention.head_count":8,
                            "llama.embedding_length":512,"llama.context_length":32768},"capabilities":["completion"]});
                        ("200 OK", show.to_string())
                    } else {
                        ("404 Not Found", String::new())
                    };
                    let reply = format!(
                        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        status,
                        body.len(),
                        body
                    );
                    let _ = sock.write_all(reply.as_bytes()).await;
                });
            }
        });
        (stand, Engines { ollama: root.clone(), llamacpp: root, ..closed() })
    }
}

fn owner(s: &AppState) -> Principal {
    principal::resolve(&s.db, ROOT, ROOT).unwrap()
}

async fn call(s: &AppState, engines: Engines, who: Principal, method: &str, uri: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let app = routes_with(engines).with_state(s.clone()).layer(Extension(who));
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = app.oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

fn session(s: &AppState, privacy: &str, efficiency: &str) -> String {
    s.db.create_session("t", privacy, "m", "ollama", efficiency, "Simple", "native").unwrap().id
}

async fn saved(s: &AppState, sid: &str) -> serde_json::Value {
    let uri = format!("/model-picker/chat?session={sid}");
    let (status, v) = call(s, closed(), owner(s), "GET", &uri, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{}", v);
    v
}

async fn automatic(s: &AppState, sid: &str, effort: &str) {
    let body = json!({"session_id": sid, "mode": "auto", "effort": effort});
    let (status, v) = call(s, closed(), owner(s), "PUT", "/model-picker/chat", body).await;
    assert_eq!(status, StatusCode::OK, "{}", v);
}

async fn ask(s: &AppState, engines: &Engines, sid: &str, privacy: &str, prompt: &str) -> (StatusCode, serde_json::Value) {
    let body = json!({"session_id": sid, "privacy_class": privacy, "prompt": prompt});
    call(s, engines.clone(), owner(s), "POST", "/model-picker/resolve", body).await
}

#[tokio::test]
async fn each_chat_keeps_its_own_choice() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let (one, two) = (session(&s, "local_only", "High"), session(&s, "local_only", "Turbo"));
    assert_eq!(saved(&s, &one).await, json!({"mode": "fixed", "effort": "high", "last_model": null}));
    assert_eq!(saved(&s, &two).await, json!({"mode": "fixed", "effort": "auto", "last_model": null}));

    automatic(&s, &one, "low").await;
    assert_eq!(saved(&s, &one).await, json!({"mode": "auto", "effort": "low", "last_model": null}));
    assert_eq!(saved(&s, &two).await["mode"], "fixed");
    // Without an effort, the stored one stays.
    let body = json!({"session_id": one, "mode": "fixed"});
    assert_eq!(call(&s, closed(), owner(&s), "PUT", "/model-picker/chat", body).await.0, StatusCode::OK);
    assert_eq!(saved(&s, &one).await, json!({"mode": "fixed", "effort": "low", "last_model": null}));
}

#[tokio::test]
async fn unknown_fields_words_and_chats_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let sid = session(&s, "local_only", "Auto");
    for body in [
        json!({"session_id": sid, "mode": "auto", "extra": 1}),
        json!({"session_id": sid, "mode": "sometimes"}),
        json!({"session_id": sid, "mode": "auto", "effort": "huge"}),
        json!({"session_id": sid, "mode": "auto", "last_model": {"provider": "p", "model_id": "m"}}),
    ] {
        let (status, _) = call(&s, closed(), owner(&s), "PUT", "/model-picker/chat", body.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}", body);
    }
    assert_eq!(saved(&s, &sid).await["mode"], "fixed", "nothing was saved");
    let uri = format!("/model-picker/chat?session={sid}&extra=1");
    assert_eq!(call(&s, closed(), owner(&s), "GET", &uri, json!({})).await.0, StatusCode::BAD_REQUEST);
    let body = json!({"session_id": sid, "privacy_class": "local_only", "prompt": "hi", "extra": 1});
    assert_eq!(call(&s, closed(), owner(&s), "POST", "/model-picker/resolve", body).await.0, StatusCode::BAD_REQUEST);

    for (method, uri, body) in [
        ("GET", "/model-picker/chat?session=nope", json!({})),
        ("PUT", "/model-picker/chat", json!({"session_id": "nope", "mode": "auto"})),
        ("POST", "/model-picker/resolve", json!({"session_id": "nope", "privacy_class": "local_only", "prompt": "hi"})),
    ] {
        assert_eq!(call(&s, closed(), owner(&s), method, uri, body).await.0, StatusCode::NOT_FOUND, "{} {}", method, uri);
    }
}

#[tokio::test]
async fn a_request_that_does_not_fit_gets_a_fixed_answer() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let sid = session(&s, "local_only", "Auto");
    let put = json!({"session_id": sid, "mode": {"marker-word": 1}});
    let post = json!({"session_id": sid, "privacy_class": "local_only", "prompt": "hi", "marker-word": 1});
    for (method, uri, body) in [("PUT", "/model-picker/chat", put), ("POST", "/model-picker/resolve", post)] {
        let (status, answer) = call(&s, closed(), owner(&s), method, uri, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{}", uri);
        assert!(answer["error"].as_str().unwrap().starts_with("Send session_id"), "{}", answer);
        assert!(!answer.to_string().contains("marker-word"), "{}", answer);
    }
    // The size limit of the server keeps its own status.
    let long = json!({"session_id": sid, "privacy_class": "local_only", "prompt": "a".repeat(3 << 20)});
    let (status, _) = call(&s, closed(), owner(&s), "POST", "/model-picker/resolve", long).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn agents_helpers_and_phones_cannot_use_automatic() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let sid = session(&s, "local_only", "Auto");
    let (agent, agent_token) = principal::issue_agent(
        &s.db,
        &IssueAgent {
            agent_id: "a1".into(),
            session_id: sid.clone(),
            caps: vec![Cap::ToolsCall, Cap::Delegate],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: Some(1),
        },
    )
    .unwrap();
    let (_, helper_token) = principal::delegation::delegate(
        &s.db,
        &agent,
        &principal::delegation::DelegateReq { caps: vec![Cap::ToolsCall], max_sandbox_mode: None, ttl_minutes: None, max_calls: None },
    )
    .map_err(|_| "delegate")
    .unwrap();
    let (_, phone_token) =
        principal::issue_device(&s.db, &IssueDevice { name: "p".into(), scopes: vec![DeviceScope::ReadApprovals], ttl_days: None }).unwrap();

    for token in [agent_token, helper_token, phone_token] {
        let who = principal::resolve(&s.db, ROOT, &token).unwrap();
        for (method, uri, body) in [
            ("GET", format!("/model-picker/chat?session={sid}"), json!({})),
            ("PUT", "/model-picker/chat".to_string(), json!({"session_id": sid, "mode": "auto"})),
            ("POST", "/model-picker/resolve".to_string(), json!({"session_id": sid, "privacy_class": "local_only", "prompt": "hi"})),
        ] {
            let (status, _) = call(&s, closed(), who.clone(), method, &uri, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{} {}", method, uri);
        }
    }
    assert_eq!(saved(&s, &sid).await["mode"], "fixed");
}

#[tokio::test]
async fn a_fixed_chat_gets_no_automatic_answer() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let (_stand, engines) = Stand::start(&["a:1b"]).await;
    let sid = session(&s, "local_only", "Auto");
    let (status, v) = ask(&s, &engines, &sid, "local_only", "hi").await;
    assert_eq!((status, v["error"].as_str()), (StatusCode::CONFLICT, Some(resolve::NOT_AUTOMATIC)));
}

#[tokio::test]
async fn a_pin_beats_automatic() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let (_stand, engines) = Stand::start(&["a:1b", "b:1b"]).await;
    let sid = session(&s, "local_only", "Auto");
    automatic(&s, &sid, "max").await;
    let body = json!({"session_id": sid, "model": {"provider": "ollama", "model_id": "b:1b"}});
    assert_eq!(call(&s, engines.clone(), owner(&s), "PUT", "/model-picker/pin", body).await.0, StatusCode::OK);
    let (status, v) = ask(&s, &engines, &sid, "local_only", "hi").await;
    assert_eq!((status, v["model_id"].as_str(), v["status"].as_str()), (StatusCode::OK, Some("b:1b"), Some("pinned")), "{}", v);
    assert_eq!(saved(&s, &sid).await["last_model"], serde_json::Value::Null);
}

#[tokio::test]
async fn the_last_model_is_kept_until_another_ranks_higher() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let (stand, engines) = Stand::start(&["b:1b"]).await;
    let (sid, other) = (session(&s, "local_only", "Auto"), session(&s, "local_only", "Auto"));
    automatic(&s, &sid, "medium").await;
    automatic(&s, &other, "medium").await;

    let (status, v) = ask(&s, &engines, &sid, "local_only", "hi").await;
    assert_eq!((status, v["model_id"].as_str(), v["provider"].as_str()), (StatusCode::OK, Some("b:1b"), Some("ollama")), "{}", v);
    assert_eq!(v["effort"], "medium");
    assert!(!v["reasons"].as_array().unwrap().is_empty());
    assert_eq!(saved(&s, &sid).await["last_model"], json!({"provider": "ollama", "model_id": "b:1b"}));

    *stand.models.lock().unwrap() = vec!["a:1b", "b:1b"];
    assert_eq!(ask(&s, &engines, &sid, "local_only", "hi").await.1["model_id"], "b:1b");
    // The other chat has no last model of its own.
    assert_eq!(saved(&s, &other).await["last_model"], serde_json::Value::Null);
    assert_eq!(ask(&s, &engines, &other, "local_only", "hi").await.1["model_id"], "a:1b");

    *stand.loaded.lock().unwrap() = vec!["a:1b"];
    assert_eq!(ask(&s, &engines, &sid, "local_only", "hi").await.1["model_id"], "a:1b");
    assert_eq!(saved(&s, &sid).await["last_model"]["model_id"], "a:1b");
}

#[tokio::test]
async fn asking_why_saves_nothing_and_changes_no_later_answer() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let (stand, engines) = Stand::start(&["b:1b"]).await;
    let sid = session(&s, "local_only", "Auto");
    automatic(&s, &sid, "medium").await;
    let why = || json!({"session_id": sid, "privacy_class": "local_only", "prompt": "hi", "explain": true});

    let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/resolve", why()).await;
    assert_eq!((status, v["model_id"].as_str()), (StatusCode::OK, Some("b:1b")), "{}", v);
    assert_eq!(saved(&s, &sid).await["last_model"], serde_json::Value::Null);

    // Without it the pick is kept, as before.
    assert_eq!(ask(&s, &engines, &sid, "local_only", "hi").await.1["model_id"], "b:1b");
    assert_eq!(saved(&s, &sid).await["last_model"]["model_id"], "b:1b");

    // Another model now ranks higher: asking why says so and keeps the old one.
    *stand.models.lock().unwrap() = vec!["a:1b", "b:1b"];
    *stand.loaded.lock().unwrap() = vec!["a:1b"];
    let (_, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/resolve", why()).await;
    assert_eq!(v["model_id"], "a:1b", "{}", v);
    assert_eq!(saved(&s, &sid).await["last_model"]["model_id"], "b:1b");
    *stand.loaded.lock().unwrap() = vec![];
    assert_eq!(ask(&s, &engines, &sid, "local_only", "hi").await.1["model_id"], "b:1b");
}

#[tokio::test]
async fn a_model_changed_to_refuse_less_is_never_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let (stand, engines) = Stand::start(&["tiny-abliterated:1b"]).await;
    let sid = session(&s, "local_only", "Auto");
    automatic(&s, &sid, "max").await;
    let (status, v) = ask(&s, &engines, &sid, "local_only", "hi").await;
    assert_eq!(status, StatusCode::CONFLICT, "{}", v);
    assert_eq!(saved(&s, &sid).await["last_model"], serde_json::Value::Null);

    *stand.models.lock().unwrap() = vec!["tiny-abliterated:1b", "z:1b"];
    assert_eq!(ask(&s, &engines, &sid, "local_only", "hi").await.1["model_id"], "z:1b");
}

#[tokio::test]
async fn a_paid_model_needs_the_switch_at_every_effort() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&["openai"]));
    let sid = session(&s, "api_ok", "Auto");
    const EFFORTS: [&str; 5] = ["low", "medium", "high", "max", "auto"];
    for effort in EFFORTS {
        automatic(&s, &sid, effort).await;
        for prompt in ["hi", "medical question"] {
            let (status, v) = ask(&s, &closed(), &sid, "api_ok", prompt).await;
            assert_eq!((status, v["error"].as_str()), (StatusCode::CONFLICT, Some(resolve::NONE_CHOSEN)), "{effort}: {v}");
        }
    }
    assert_eq!(saved(&s, &sid).await["last_model"], serde_json::Value::Null);

    call(&s, closed(), owner(&s), "PUT", "/model-picker/allow-paid", json!({"allow": true})).await;
    for effort in EFFORTS {
        automatic(&s, &sid, effort).await;
        let (status, v) = ask(&s, &closed(), &sid, "api_ok", "hi").await;
        assert_eq!((status, v["model_id"].as_str()), (StatusCode::OK, Some("gpt-4.1")), "{effort}: {v}");
    }
}

#[tokio::test]
async fn an_unknown_price_is_not_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&["deepseek"]));
    let sid = session(&s, "api_ok", "Auto");
    automatic(&s, &sid, "max").await;
    call(&s, closed(), owner(&s), "PUT", "/model-picker/allow-paid", json!({"allow": true})).await;
    let (status, v) = ask(&s, &closed(), &sid, "api_ok", "hi").await;
    assert_eq!(status, StatusCode::CONFLICT, "{}", v);
    assert_eq!(saved(&s, &sid).await["last_model"], serde_json::Value::Null);
}

#[tokio::test]
async fn the_stricter_privacy_class_applies() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&["openai"]));
    let (local, open) = (session(&s, "local_only", "Auto"), session(&s, "api_ok", "Auto"));
    automatic(&s, &local, "auto").await;
    automatic(&s, &open, "auto").await;
    call(&s, closed(), owner(&s), "PUT", "/model-picker/allow-paid", json!({"allow": true})).await;
    for (sid, requested) in [(&local, "api_ok"), (&open, "local_only"), (&open, "self_hosted"), (&open, "fleet"), (&open, "no-such-class")] {
        let (status, v) = ask(&s, &closed(), sid, requested, "hi").await;
        assert_eq!((status, v["error"].as_str()), (StatusCode::CONFLICT, Some(resolve::NONE_PRIVATE)), "{}", v);
    }
    let (status, v) = ask(&s, &closed(), &open, "api_ok", "hi").await;
    assert_eq!((status, v["privacy_class"].as_str()), (StatusCode::OK, Some("api_ok")), "{}", v);
}

#[tokio::test]
async fn an_unreadable_stored_choice_is_an_error_until_set_again() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let (_stand, engines) = Stand::start(&["a:1b"]).await;
    let sid = session(&s, "local_only", "Auto");
    s.db.set_setting(&format!("model_picker.auto.{sid}"), &json!({"mode": "sometimes"}), true).unwrap();

    let uri = format!("/model-picker/chat?session={sid}");
    assert_eq!(call(&s, closed(), owner(&s), "GET", &uri, json!({})).await.0, StatusCode::INTERNAL_SERVER_ERROR);
    let (status, v) = ask(&s, &engines, &sid, "local_only", "hi").await;
    assert_eq!((status, v["error"].as_str()), (StatusCode::CONFLICT, Some(remember::UNREADABLE)));

    automatic(&s, &sid, "low").await;
    assert_eq!(saved(&s, &sid).await, json!({"mode": "auto", "effort": "low", "last_model": null}));
    assert_eq!(ask(&s, &engines, &sid, "local_only", "hi").await.0, StatusCode::OK);
}

#[tokio::test]
async fn the_local_only_lock_applies_to_resolve() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&["openai"]));
    let sid = session(&s, "api_ok", "Auto");
    automatic(&s, &sid, "auto").await;
    call(&s, closed(), owner(&s), "PUT", "/model-picker/allow-paid", json!({"allow": true})).await;
    s.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({"enabled": true}), true).unwrap();
    let (status, v) = ask(&s, &closed(), &sid, "api_ok", "hi").await;
    assert_eq!((status, v["error"].as_str()), (StatusCode::CONFLICT, Some(resolve::NONE_PRIVATE)), "{}", v);
}

#[tokio::test]
async fn a_high_stakes_message_raises_the_effort_used() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let (_stand, engines) = Stand::start(&["a:1b"]).await;
    let sid = session(&s, "local_only", "Auto");
    automatic(&s, &sid, "low").await;
    let (status, v) = ask(&s, &engines, &sid, "local_only", "a medical question").await;
    assert_eq!((status, v["effort"].as_str()), (StatusCode::OK, Some("high")), "{}", v);
    assert!(v["reasons"].to_string().contains("high-stakes"), "{}", v);
    assert_eq!(saved(&s, &sid).await["effort"], "low");
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Every text and blob value in every table.
fn all_rows(s: &AppState) -> String {
    s.db.with_conn(|c| {
        let mut names = c.prepare("SELECT name FROM sqlite_master WHERE type = 'table'")?;
        let names = names.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        let mut all = String::new();
        for name in names {
            let mut stmt = c.prepare(&format!("SELECT * FROM \"{name}\""))?;
            let columns = stmt.column_count();
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                for i in 0..columns {
                    if let rusqlite::types::ValueRef::Text(t) | rusqlite::types::ValueRef::Blob(t) = row.get_ref(i)? {
                        all.push_str(&String::from_utf8_lossy(t));
                        all.push('\n');
                    }
                }
            }
        }
        Ok(all)
    })
    .unwrap()
}

#[tokio::test]
async fn resolve_keeps_nothing_of_the_message_and_only_lists_models() {
    const MARK: &str = "zzq-marker-7731";
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[]));
    let (stand, engines) = Stand::start(&["a:1b"]).await;
    let sid = session(&s, "local_only", "Auto");
    automatic(&s, &sid, "auto").await;

    let log = Captured::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    // With a second dispatcher alive, a log line first reached by another test
    // is not switched off for this one.
    let _second = tracing::Dispatch::new(tracing_subscriber::fmt().with_writer(std::io::sink).finish());
    tracing::info!("log-is-captured");

    let prompt = format!("write a python function {MARK}");
    let (status, v) = ask(&s, &engines, &sid, "local_only", &prompt).await;
    assert_eq!(status, StatusCode::OK, "{}", v);
    assert!(!v.to_string().contains(MARK));
    // A refused request does not repeat it either.
    let body = json!({"session_id": sid, "privacy_class": "local_only", "prompt": prompt, "extra": 1});
    let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/resolve", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!v.to_string().contains(MARK));

    let rows = all_rows(&s);
    assert!(rows.contains("last_model"), "the tables were read");
    assert!(!rows.contains(MARK));
    let logged = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(logged.contains("log-is-captured"), "the log was read");
    assert!(!logged.contains(MARK));

    let seen = stand.seen.lock().unwrap();
    assert!(seen.iter().any(|r| r.starts_with("GET /api/tags")), "the engine was asked for its list");
    for request in seen.iter() {
        assert!(!request.contains(MARK));
        let listing = ["GET /api/tags ", "GET /api/ps ", "POST /api/show ", "GET /props "];
        assert!(listing.iter().any(|p| request.starts_with(p)), "{}", request);
    }
}
