//! The picker's promises: privacy first, honest unknowns, no silent paid
//! pick or swap, blocked files stay out, owner only.

use super::choose::*;
use super::gather::{self, fit, Arch, Engines, Hardware};
use super::*;
use crate::principal::{self, Cap, DeviceScope, IssueAgent, IssueDevice, Principal};
use crate::providers::Destination;
use crate::router::TaskType;
use axum::{body::Body, http::Request};
use std::path::Path;
use std::sync::{Arc, RwLock};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

const ROOT: &str = "test-token-0123456789abcdef0123456789";

// ---------- the choice function ----------

fn entry(provider: &str, model: &str, dest: Destination) -> Entry {
    Entry {
        provider: provider.into(),
        model_id: model.into(),
        aka: Vec::new(),
        endpoint: None,
        name: model.into(),
        group: if dest == Destination::Internet { Group::Api } else { Group::Device },
        device: "This computer".into(),
        destination: dest,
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
        paid: dest == Destination::Internet,
        price: None,
        not_for_chat: None,
    }
}

fn local(model: &str) -> Entry {
    entry("ollama", model, Destination::ThisComputer)
}

fn api(model: &str, price: Option<f64>) -> Entry {
    let mut e = entry("openai", model, Destination::Internet);
    e.fit.badge = Badge::NotHere;
    e.price = price.map(|p| Price { input_per_m: p, output_per_m: p });
    // Better on every other count than any local model.
    e.loaded = Field::of(Source::Reported, Some(true));
    e.tok_per_sec = Field::of(Source::Measured, Some(10_000.0));
    e
}

fn key(e: &Entry) -> Key {
    Key::of(e)
}

fn pick(entries: &[Entry], privacy: &str, allow_paid: bool, pin: Option<&Key>, default: Option<&Key>) -> Choice {
    choose(&Input {
        entries,
        task: TaskType::General,
        context_needed: 4096,
        privacy_class: privacy,
        allow_paid,
        results: &Default::default(),
        pin,
        default,
    })
}

#[test]
fn same_input_gives_the_same_pick_in_any_order() {
    let mut list = vec![local("b"), local("a"), local("c")];
    let first = pick(&list, "api_ok", false, None, None);
    assert_eq!(first, pick(&list, "api_ok", false, None, None));
    list.reverse();
    assert_eq!(first, pick(&list, "api_ok", false, None, None));
    assert_eq!(first.pick.unwrap().model_id, "a");
    assert_eq!(first.runners_up.len(), 2);
    assert!(first.runners_up.iter().all(|r| !r.why_not.is_empty()));
}

#[test]
fn local_only_never_yields_or_suggests_a_non_local_entry() {
    let mut lan = entry("ollama", "lan", Destination::LocalNetwork);
    lan.loaded = Field::of(Source::Reported, Some(true));
    let mut fleet = local("fleet");
    fleet.group = Group::Fleet;
    let paid = api("cloud", Some(1.0));
    let mut weak = local("weak");
    weak.fit.badge = Badge::Unknown;
    weak.tok_per_sec = Field::of(Source::Measured, Some(1.0));
    let list = vec![paid.clone(), lan.clone(), fleet.clone(), weak.clone()];

    let c = pick(&list, "local_only", true, None, Some(&key(&paid)));
    assert_eq!(c.pick.as_ref().unwrap().model_id, "weak");
    for r in &c.runners_up {
        assert_eq!(r.model.model_id, "weak", "nothing non-local may even be suggested: {:?}", r);
    }
    // With nothing local left there is no pick at all.
    let c = pick(&list[..3], "local_only", true, None, Some(&key(&paid)));
    assert_eq!(c.pick, None);
    assert!(c.runners_up.is_empty());
    // A pin does not get round it.
    for pinned in [&paid, &lan, &fleet] {
        let c = pick(&list, "local_only", true, Some(&key(pinned)), None);
        assert_eq!((c.status, c.pick), ("pinned_unavailable", None), "{}", pinned.model_id);
    }
    // Unknown classes are treated as Local Only.
    assert_eq!(pick(&list, "nonsense", true, None, None).pick.unwrap().model_id, "weak");
}

#[test]
fn a_paid_model_needs_permission_and_a_known_price() {
    let free = local("free");
    let priced = api("priced", Some(1.0));
    let unpriced = api("unpriced", None);
    let only_paid = vec![priced.clone(), unpriced.clone()];

    assert_eq!(pick(&only_paid, "api_ok", false, None, Some(&key(&priced))).pick, None, "not allowed");
    let c = pick(&only_paid, "api_ok", true, None, None);
    assert_eq!(c.pick.unwrap().model_id, "priced");
    assert!(c.reasons[0].contains("$1"), "the price is shown: {:?}", c.reasons);
    assert_eq!(pick(&only_paid[1..], "api_ok", true, None, None).pick, None, "an unknown price is not free");
    // Local first, whatever the paid model's speed.
    let c = pick(&[priced, free], "api_ok", true, None, None);
    assert_eq!(c.pick.unwrap().model_id, "free");
    assert!(c.runners_up[0].why_not.contains("costs money"));
}

#[test]
fn a_pin_is_never_overridden_and_a_missing_one_asks() {
    let best = local("best");
    let mut slow = local("slow");
    slow.fit.badge = Badge::TooLarge;
    slow.running = false;
    let list = vec![best, slow.clone()];
    let c = pick(&list, "api_ok", false, Some(&key(&slow)), None);
    assert_eq!((c.status, c.pick.unwrap().model_id.as_str()), ("pinned", "slow"));
    assert!(c.reasons.iter().any(|r| r.contains("Start it")));

    let gone = Key { provider: "ollama".into(), model_id: "removed".into() };
    let c = pick(&list, "api_ok", false, Some(&gone), None);
    assert_eq!((c.status, c.pick), ("pinned_unavailable", None));
    assert!(c.reasons.iter().any(|r| r.contains("Choose another")));
}

#[test]
fn blocked_files_are_never_picked() {
    let mut bad = local("bad");
    bad.file_check = Some(FileCheck { status: "suspicious", detail: "x".into(), blocked: true });
    let list = vec![bad.clone()];
    assert_eq!(pick(&list, "api_ok", false, None, Some(&key(&bad))).pick, None);
    let c = pick(&list, "api_ok", false, Some(&key(&bad)), None);
    assert_eq!((c.status, c.pick), ("pinned_unavailable", None));
}

#[test]
fn too_little_data_uses_the_default_and_says_so() {
    let mut a = local("a");
    a.fit.badge = Badge::Unknown;
    let mut b = local("b");
    b.fit.badge = Badge::Unknown;
    let c = pick(&[a.clone(), b.clone()], "api_ok", false, None, Some(&key(&b)));
    assert_eq!((c.status, c.pick.unwrap().model_id.as_str()), ("default", "b"));
    assert_eq!(c.reasons, vec!["Not enough data, using the default.".to_string()]);
    assert_eq!(pick(&[a, b], "api_ok", false, None, None).status, "none");
}

#[test]
fn context_too_small_or_not_running_is_skipped_with_a_reason() {
    let mut small = local("small");
    small.loaded_ctx = Field::of(Source::Reported, Some(2048));
    let mut off = local("off");
    off.running = false;
    let c = pick(&[small, off, local("ok")], "api_ok", false, None, None);
    assert_eq!(c.pick.unwrap().model_id, "ok");
    let why: Vec<&str> = c.runners_up.iter().map(|r| r.why_not.as_str()).collect();
    assert!(why.iter().any(|w| w.contains("2048")), "{:?}", why);
    assert!(why.iter().any(|w| w.contains("Start it")), "{:?}", why);
}

#[test]
fn measured_code_tests_count_only_with_enough_runs() {
    let list = vec![local("a"), local("b")];
    let run = |n: u32| {
        let results = [(("ollama".to_string(), "b".to_string()), (n, n))].into_iter().collect();
        choose(&Input {
            entries: &list,
            task: TaskType::Coding,
            context_needed: 4096,
            privacy_class: "api_ok",
            allow_paid: false,
            results: &results,
            pin: None,
            default: None,
        })
    };
    assert_eq!(run(MIN_SAMPLES - 1).pick.unwrap().model_id, "a");
    assert_eq!(run(MIN_SAMPLES).pick.unwrap().model_id, "b");
}

// ---------- fit ----------

fn hw(ram: f64, gpu: Option<f64>) -> Hardware {
    Hardware { free_ram_gb: ram, free_gpu_gb: gpu, gpu_reading_reliable: true }
}

#[test]
fn fit_sums_and_badges() {
    let f = fit(&hw(16.0, Some(8.0)), Some(4.0), Some(1.0), 0.5, 8192, false);
    let sum = f.sum.unwrap();
    assert_eq!((sum.extra_gb, sum.total_gb), (1.15, Some(6.15)));
    assert_eq!(f.badge, Badge::Fits);
    assert!(f.reason.contains("estimate"));
    let badge = |ram, gpu, weights| fit(&hw(ram, gpu), Some(weights), Some(1.0), 0.0, 8192, false).badge;
    assert_eq!(badge(16.0, Some(8.0), 10.0), Badge::PartlyOnGpu);
    assert_eq!(badge(4.0, Some(8.0), 20.0), Badge::TooLarge);
    assert_eq!(badge(16.0, None, 10.0), Badge::Fits);
    assert_eq!(badge(8.0, None, 10.0), Badge::TooLarge);
    let mut shaky = hw(16.0, Some(3.0));
    shaky.gpu_reading_reliable = false;
    assert_eq!(fit(&shaky, Some(6.0), Some(1.0), 0.0, 8192, false).badge, Badge::Unknown);
}

#[test]
fn unknown_stays_unknown() {
    let f = fit(&hw(16.0, None), Some(4.0), None, 0.0, 8192, false);
    assert_eq!((f.badge, f.sum.unwrap().total_gb), (Badge::Unknown, None));
    assert_eq!(fit(&hw(16.0, None), None, Some(1.0), 0.0, 8192, false).badge, Badge::Unknown);
    assert_eq!(fit(&hw(2.0, None), Some(40.0), None, 0.0, 8192, false).badge, Badge::TooLarge);
    assert_eq!(Arch::default().context_gb(8192, "f16"), None);
    let v: Field<u64> = Field::of(Source::Reported, None);
    assert_eq!((v.value, v.source), (None, Source::Unknown));
}

// ---------- the collected list and the routes ----------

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

fn discovery(files: &[&Path], api: &[&str]) -> serde_json::Value {
    let field = |value: serde_json::Value| json!({"value": value, "source": "test", "confidence": "high", "timestamp": "t"});
    let models: Vec<_> = files
        .iter()
        .map(|p| {
            let name = p.file_stem().unwrap().to_str().unwrap();
            json!({"id": name, "name": name, "source_runtime": "llamacpp_dir", "format": "GGUF", "quant": "Q4_K_M",
                   "size_gb": 0.0, "est_params_b": 4.0, "path_or_ref": p.to_str().unwrap(), "license_hint": "", "endpoint": null})
        })
        .collect();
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
        "runtimes": [], "local_models": models, "api_providers": providers,
        "recommendations": {"default_profile":"Balanced","selected_backend":"CPU","usable_compute_gb":8.0,"est_memory_bandwidth_gbps":50.0,"picks":[],"profiles":[],"summary_plain_language":""},
        "never_auto_changed": []
    })
}

/// An address nothing listens on.
fn closed() -> Engines {
    Engines { ollama: "http://127.0.0.1:1".into(), llamacpp: "http://127.0.0.1:1".into(), host: None }
}

/// A fake Ollama with one model.
async fn fake_ollama() -> Engines {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = if head.starts_with("GET /api/tags") {
                    json!({"models":[{"name":"tiny:1b","size":1073741824u64,"details":{"quantization_level":"Q8_0"}}]})
                } else if head.starts_with("POST /api/show") {
                    json!({"model_info":{"llama.block_count":10,"llama.attention.head_count":8,"llama.attention.head_count_kv":8,
                                         "llama.embedding_length":512,"llama.context_length":32768},"capabilities":["completion"]})
                } else {
                    json!({"models":[]})
                }
                .to_string();
                let reply = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(reply.as_bytes()).await;
            });
        }
    });
    Engines { ollama: root, llamacpp: "http://127.0.0.1:1".into(), host: None }
}

fn gguf(dir: &Path, name: &str, template: &str) -> std::path::PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, crate::model_integrity::scanner::build_test_gguf(Some(template), &[])).unwrap();
    p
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

fn session(s: &AppState, privacy: &str) -> String {
    s.db.create_session("t", privacy, "m", "ollama", "Auto", "Simple", "native").unwrap().id
}

#[tokio::test]
async fn engine_facts_are_reported_and_sample_fleet_data_never_appears() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[], &[]));
    assert!(!s.fleet.nodes.read().unwrap().is_empty(), "the sample nodes exist");
    let got = gather::gather(&s, &fake_ollama().await, 8192).await;
    let text = serde_json::to_string(&got.entries).unwrap();
    for sample in ["node_mac_bridge", "node_main_host", "Mac Helper", "qwen3-8b-q4", "fleet"] {
        assert!(!text.contains(sample), "{}", sample);
    }
    let m = got.entries.iter().find(|e| e.model_id == "tiny:1b").unwrap();
    assert_eq!((m.disk_gb.value, m.disk_gb.source), (Some(1.0), Source::Reported));
    assert_eq!(m.quant.value.as_deref(), Some("Q8_0"));
    assert_eq!(m.declared_ctx.value, Some(32768));
    assert_eq!(m.loaded.value, Some(false));
    assert_eq!((m.licence.source, m.tok_per_sec.source), (Source::Unknown, Source::Unknown));
    let sum = m.fit.sum.as_ref().unwrap();
    // 2 * 10 layers * 8 heads * 64 * 2 bytes * 8192 tokens.
    assert_eq!(sum.context_gb, Some(0.16));
    assert_eq!(sum.total_gb, Some(1.81));
}

#[tokio::test]
async fn a_bad_file_cannot_be_used_or_pinned() {
    let dir = tempfile::tempdir().unwrap();
    let bad = gguf(dir.path(), "bad-q4.gguf", "{{ ''.__class__.__mro__[1].__subclasses__() }}");
    let good = gguf(dir.path(), "good-q4.gguf", "{{ x }}");
    let s = state(dir.path(), discovery(&[&bad, &good], &[]));
    crate::model_integrity::observe(&s.db, &bad).unwrap();
    crate::model_integrity::observe(&s.db, &good).unwrap();
    let sid = session(&s, "local_only");

    let got = gather::gather(&s, &closed(), 8192).await;
    let check = |name: &str| got.entries.iter().find(|e| e.name == name).unwrap().file_check.clone().unwrap();
    assert_eq!((check("bad-q4").status, check("bad-q4").blocked), ("suspicious", true));
    assert_eq!((check("good-q4").status, check("good-q4").blocked), ("not_checked", false));

    let body = json!({"session_id": sid, "provider": "llamacpp", "model_id": bad.to_str().unwrap()});
    let (status, v) = call(&s, closed(), owner(&s), "POST", "/model-picker/use", body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{}", v);
    let body = json!({"session_id": sid, "model": {"provider": "llamacpp", "model_id": bad.to_str().unwrap()}});
    assert_eq!(call(&s, closed(), owner(&s), "PUT", "/model-picker/pin", body).await.0, StatusCode::CONFLICT);

    // A file that changed after it was recorded is refused too.
    std::fs::write(&good, b"GGUF-changed-and-longer-than-before-xxxxxxxxxxxxxxxxxxxxxxx").unwrap();
    let body = json!({"session_id": sid, "provider": "llamacpp", "model_id": good.to_str().unwrap()});
    assert_eq!(call(&s, closed(), owner(&s), "POST", "/model-picker/use", body).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn pins_are_kept_per_chat_and_a_vanished_model_asks() {
    let dir = tempfile::tempdir().unwrap();
    let file = gguf(dir.path(), "m-q4.gguf", "{{ x }}");
    let s = state(dir.path(), discovery(&[&file], &[]));
    let (sid, other) = (session(&s, "local_only"), session(&s, "local_only"));
    let id = file.to_str().unwrap().to_string();
    let body = json!({"session_id": sid, "model": {"provider": "llamacpp", "model_id": id}});
    assert_eq!(call(&s, closed(), owner(&s), "PUT", "/model-picker/pin", body).await.0, StatusCode::OK);

    let list = |sid: &str| json!({"session_id": sid});
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", list(&sid)).await;
    assert_eq!(v["choice"]["status"], "pinned", "{}", v);
    assert_eq!(v["fleet_note"], gather::NO_FLEET);
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", list(&other)).await;
    assert_eq!(v["pin"], serde_json::Value::Null);

    *s.discovery.write().unwrap() = Some(serde_json::from_value(discovery(&[], &[])).unwrap());
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", list(&sid)).await;
    assert_eq!(v["choice"]["status"], "pinned_unavailable", "{}", v);
    assert_eq!(v["choice"]["pick"], serde_json::Value::Null);

    let (_, v) = call(&s, closed(), owner(&s), "PUT", "/model-picker/pin", json!({"session_id": sid})).await;
    assert_eq!(v["pin"], serde_json::Value::Null);
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", list(&sid)).await;
    assert_eq!(v["pin"], serde_json::Value::Null);
}

#[tokio::test]
async fn the_chat_privacy_and_the_paid_switch_apply_to_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[], &["openai", "qwen", "deepseek"]));
    let local = session(&s, "local_only");
    let open = session(&s, "api_ok");
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", json!({"session_id": local, "privacy_class": "api_ok"})).await;
    assert_eq!(v["privacy_class"], "local_only");
    assert!(v["entries"].as_array().unwrap().iter().filter(|e| e["paid"] == true).all(|e| e["allowed_by_privacy"] == false));
    let body = json!({"session_id": local, "provider": "openai", "model_id": "gpt-4.1"});
    assert_eq!(call(&s, closed(), owner(&s), "POST", "/model-picker/use", body).await.0, StatusCode::CONFLICT);

    let list = json!({"session_id": open, "privacy_class": "api_ok"});
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", list.clone()).await;
    assert_eq!((v["allow_paid"].clone(), v["choice"]["pick"].clone()), (json!(false), serde_json::Value::Null), "{}", v);
    // A model with no price row shows no price, not zero.
    let deepseek = v["entries"].as_array().unwrap().iter().find(|e| e["model_id"] == "deepseek-chat").unwrap();
    assert_eq!(deepseek["price"], serde_json::Value::Null);

    call(&s, closed(), owner(&s), "PUT", "/model-picker/allow-paid", json!({"allow": true})).await;
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", list).await;
    assert_eq!(v["choice"]["pick"]["model_id"], "gpt-4.1", "{}", v);
}

#[tokio::test]
async fn agents_helpers_and_phones_get_403() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[], &[]));
    let sid = session(&s, "local_only");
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
            ("POST", "/model-picker", json!({})),
            ("POST", "/model-picker/use", json!({"provider": "p", "model_id": "m"})),
            ("PUT", "/model-picker/pin", json!({"session_id": sid})),
            ("GET", &format!("/model-picker/pin?session_id={}", sid), json!({})),
            ("PUT", "/model-picker/allow-paid", json!({"allow": true})),
        ] {
            let (status, _) = call(&s, closed(), who.clone(), method, uri, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{} {}", method, uri);
        }
    }
    assert!(!allow_paid(&s));
}

#[tokio::test]
async fn an_engine_that_never_answers_does_not_hold_up_the_list() {
    let dir = tempfile::tempdir().unwrap();
    let s = state(dir.path(), discovery(&[], &[]));
    // Accepts connections and says nothing.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let engines = Engines { ollama: root.clone(), llamacpp: root, host: None };
    let start = std::time::Instant::now();
    let got = gather::gather(&s, &engines, 8192).await;
    assert!(start.elapsed() < std::time::Duration::from_secs(5), "{:?}", start.elapsed());
    assert!(got.entries.iter().any(|e| e.provider == "local_builtin"));
}

#[test]
fn shape_and_licence_are_read_from_the_file_header() {
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend(3u64.to_le_bytes());
    let text = |b: &mut Vec<u8>, s: &str| {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s.as_bytes());
    };
    text(&mut b, "general.license");
    b.extend(8u32.to_le_bytes());
    text(&mut b, "apache-2.0");
    text(&mut b, "llama.block_count");
    b.extend(4u32.to_le_bytes());
    b.extend(12u32.to_le_bytes());
    text(&mut b, "llama.context_length");
    b.extend(10u32.to_le_bytes());
    b.extend(4096u64.to_le_bytes());
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("h.gguf");
    std::fs::write(&p, &b).unwrap();
    let a = gather::read_arch(&p).unwrap();
    assert_eq!((a.licence.as_deref(), a.layers, a.ctx), (Some("apache-2.0"), Some(12), Some(4096)));
    // Cut short: what was read is kept, the rest stays unknown.
    std::fs::write(&p, &b[..b.len() - 6]).unwrap();
    assert_eq!(gather::read_arch(&p).unwrap().ctx, None);
}

// ---------- names the chat uses, and the server TOOL starts ----------

#[tokio::test]
async fn files_are_named_as_the_chat_names_them() {
    let dir = tempfile::tempdir().unwrap();
    let a = gguf(dir.path(), "a-q4.gguf", "{{ x }}");
    let b = gguf(dir.path(), "b-q4.gguf", "{{ x }}");
    let mut report = discovery(&[&a, &b], &[]);
    report["local_models"][0]["source_runtime"] = json!("lmstudio");
    report["local_models"][1]["source_runtime"] = json!("hf_cache");
    let s = state(dir.path(), report);
    let got = gather::gather(&s, &closed(), 8192).await;
    let provider = |p: &Path| got.entries.iter().find(|e| e.model_id == p.to_str().unwrap()).unwrap().provider.clone();
    assert_eq!((provider(&a).as_str(), provider(&b).as_str()), ("lmstudio", "llamacpp"));
    // A file that is not running cannot be taken into use.
    let body = json!({"provider": "llamacpp", "model_id": b.to_str().unwrap()});
    assert_eq!(call(&s, closed(), owner(&s), "POST", "/model-picker/use", body).await.0, StatusCode::CONFLICT);
}

/// engine_host's stand-in for llama-server, built once per test run.
fn fake_llama() -> &'static Path {
    static BIN: std::sync::OnceLock<(tempfile::TempDir, std::path::PathBuf)> = std::sync::OnceLock::new();
    &BIN.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("fake_llama_server.rs");
        std::fs::write(&source, include_str!("../engine_host/testdata/fake_llama_server.rs")).unwrap();
        let out = dir.path().join(if cfg!(windows) { "llama-server.exe" } else { "llama-server" });
        let status = std::process::Command::new(std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into()))
            .args(["--edition", "2021", "-o"])
            .arg(&out)
            .arg(&source)
            .status()
            .expect("rustc runs");
        assert!(status.success());
        (dir, out)
    })
    .1
}

#[tokio::test]
async fn the_running_server_and_its_file_are_one_entry_without_its_key() {
    use crate::engine_host::{model_id_of, running, Host, HostConfig, Phase, StartRequest};
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join(fake_llama().file_name().unwrap());
    if std::fs::hard_link(fake_llama(), &program).is_err() {
        std::fs::copy(fake_llama(), &program).unwrap();
    }
    std::fs::write(bin.join("mode"), "ok").unwrap();
    let models = dir.path().join("models");
    std::fs::create_dir_all(&models).unwrap();
    let file = gguf(&models, "tiny-q4.gguf", "{{ x }}");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let s = state(&data, discovery(&[&file], &[]));
    crate::model_integrity::observe(&s.db, &file).unwrap();
    let host = Host::new(HostConfig {
        search_dirs: Some(vec![bin.clone()]),
        start_deadline: std::time::Duration::from_secs(60),
        probe_timeout: std::time::Duration::from_secs(20),
    });
    let engines = Engines { host: Some(host.clone()), ..closed() };
    let path = file.to_str().unwrap().to_string();
    assert_eq!(running(Some(&host)), None, "nothing started");

    let req = StartRequest {
        program: program.to_string_lossy().into_owned(),
        model_id: model_id_of(&path),
        context: Some(8192),
        parallel: Some(2),
        ..Default::default()
    };
    host.start(s.db.clone(), data.clone(), "owner".into(), req).await.expect("start");
    // The process is up but not yet checked.
    assert_eq!(running(Some(&host)), None, "starting");
    for _ in 0..600 {
        if host.status().await.state == Phase::Ready {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let run = running(Some(&host)).expect("ready");
    assert_eq!((run.model_id.as_str(), run.context, run.ready), ("tiny-q4.gguf", Some(4096), true));
    assert_eq!(run.model_file, model_id_of(&path));
    let key = crate::engine_host::key_for(&reqwest::Url::parse(&run.base_url).unwrap()).expect("our server");
    assert!(!serde_json::to_string(&run).unwrap().contains(&key));

    let got = gather::gather(&s, &engines, 8192).await;
    let ours: Vec<_> = got.entries.iter().filter(|e| e.name.starts_with("tiny-q4")).collect();
    assert_eq!(ours.len(), 1, "one entry, not a file and a server");
    assert_eq!((ours[0].provider.as_str(), ours[0].model_id.as_str()), ("llamacpp", "tiny-q4.gguf"));
    assert_eq!(ours[0].endpoint.as_deref(), Some(run.base_url.as_str()));
    assert!(!serde_json::to_string(&got.entries).unwrap().contains(&key));

    // A choice made by the file's path still means this entry.
    let body = json!({"provider": "llamacpp", "model_id": path});
    let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/use", body).await;
    assert_eq!((status, v["model_id"].as_str()), (StatusCode::OK, Some("tiny-q4.gguf")), "{}", v);
    assert!(!v.to_string().contains(&key));

    host.stop(&s.db, "owner");
    assert_eq!(running(Some(&host)), None, "stopped");
    let got = gather::gather(&s, &engines, 8192).await;
    assert!(got.entries.iter().any(|e| e.model_id == path && !e.running));
    // The server's name is gone: a choice of it is refused, not replaced.
    let body = json!({"provider": "llamacpp", "model_id": "tiny-q4.gguf"});
    assert_eq!(call(&s, engines, owner(&s), "POST", "/model-picker/use", body).await.0, StatusCode::NOT_FOUND);
}
