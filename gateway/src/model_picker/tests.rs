//! The picker's promises: privacy first, honest unknowns, no silent paid
//! pick or swap, blocked files stay out, owner only.

use super::choose::*;
use super::gather::{self, fit, Arch, Engines, Hardware};
use super::load::{LoadConfig, Loads};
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

// ---------- the choice function ----------

fn entry(provider: &str, model: &str, dest: Destination) -> Entry {
    Entry {
        provider: provider.into(),
        model_id: model.into(),
        hosted: false,
        split_unknown: false,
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
        refusals_removed: None,
        suggested_ctx: None,
        basis: None,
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
        pin_unchecked: None,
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

    let gone = Key { provider: "ollama".into(), model_id: "removed".into(), hosted: false };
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
    assert_eq!(c.reasons[0], "Your current model was kept.");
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
            pin_unchecked: None,
            default: None,
        })
    };
    assert_eq!(run(MIN_SAMPLES - 1).pick.unwrap().model_id, "a");
    assert_eq!(run(MIN_SAMPLES).pick.unwrap().model_id, "b");
}

// ---------- fit ----------

fn hw(ram: f64, gpu: Option<f64>) -> Hardware {
    Hardware { free_ram_gb: ram, free_gpu_gb: gpu, gpu_reading_reliable: true, cards: gpu.is_some() as usize, unified: false, kept_free_gb: None }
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
        "os": field(json!({"family":"linux","name":"l","version":"1","kernel":"1","arch":"x86_64","is_wsl2":false,"topology_note":""})),
        "cpu": field(json!({"brand":"c","physical_cores":4,"logical_cores":8,"simd_features":[],"recommended_decode_threads":4,"recommended_prefill_threads":8})),
        "memory": field(json!({"total_gb":16.0,"available_gb":8.0,"swap_total_gb":0.0,"swap_used_gb":0.0,"unified_memory":false,"usable_for_models_gb":8.0})),
        "gpus": field(json!([])),
        "storage": field(json!({"model_dir":"m","free_gb":100.0,"total_gb":200.0,"disk_kind":"SSD","est_read_gbps":3.0,"warning":null})),
        "runtimes": [], "local_models": models, "api_providers": providers,
        "recommendations": {"default_profile":"Balanced","selected_backend":"CPU","usable_compute_gb":8.0,"est_memory_bandwidth_gbps":50.0,"picks":[],"profiles":[],"summary_plain_language":""},
        "never_auto_changed": []
    })
}

/// Longer than any test machine needs: a wait ends as soon as the answer
/// comes, so no result depends on how fast the machine is.
const PATIENT: std::time::Duration = std::time::Duration::from_secs(60);

/// An address nothing listens on.
fn closed() -> Engines {
    Engines {
        ollama: "http://127.0.0.1:1".into(),
        llamacpp: "http://127.0.0.1:1".into(),
        host: None,
        file_deadline: PATIENT,
        probe_timeout: PATIENT,
        detail_deadline: PATIENT,
        build_client: gather::probe_client,
        free_ram_gb: gather::free_ram_gb,
    }
}

/// A fake Ollama with one model.
async fn fake_ollama() -> Engines {
    let tags = json!({"models":[{"name":"tiny:1b","size":1073741824u64,"details":{"quantization_level":"Q8_0"}}]});
    let show = json!({"model_info":{"llama.block_count":10,"llama.attention.head_count":8,"llama.attention.head_count_kv":8,
                                    "llama.embedding_length":512,"llama.context_length":32768},"capabilities":["completion"]});
    fake_ollama_with(tags, Some(show)).await
}

/// `show` None: `/api/show` fails.
async fn fake_ollama_with(tags: serde_json::Value, show: Option<serde_json::Value>) -> Engines {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let (tags, show) = (tags.clone(), show.clone());
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let (status, body) = if head.starts_with("GET /api/tags") {
                    ("200 OK", tags.to_string())
                } else if head.starts_with("POST /api/show") {
                    show.map_or(("500 Internal Server Error", String::new()), |v| ("200 OK", v.to_string()))
                } else {
                    ("200 OK", json!({"models":[]}).to_string())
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
    Engines { ollama: root, ..closed() }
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
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    s.fleet.nodes.write().unwrap().push(json!({"id": "node_made_up", "name": "Made-up computer", "loaded_models": ["made-up-model-q4"]}));
    let got = gather::gather(&s, &fake_ollama().await, 8192).await;
    let text = serde_json::to_string(&got.entries).unwrap();
    for sample in ["node_made_up", "Made-up computer", "made-up-model-q4", "fleet"] {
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
async fn only_models_that_exist_are_offered() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let file = gguf(dir.path(), "m-q4.gguf", "{{ x }}");
    let s = state(dir.path(), discovery(&[&file], &[]));
    let engines = fake_ollama().await;
    let sid = session(&s, "local_only");
    // What is on this computer: Ollama's one model, the one file, the diagnostic.
    let there: std::collections::BTreeSet<(String, String)> = [
        ("ollama".to_string(), "tiny:1b".to_string()),
        ("llamacpp".to_string(), file.to_str().unwrap().to_string()),
        ("local_builtin".to_string(), "qwen3-4b-local".to_string()),
    ]
    .into();
    let pair = |v: &serde_json::Value| (v["provider"].as_str().unwrap().to_string(), v["model_id"].as_str().unwrap().to_string());

    let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker", json!({"session_id": sid})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let listed: std::collections::BTreeSet<_> = v["entries"].as_array().unwrap().iter().map(pair).collect();
    assert_eq!(listed, there);

    let body = json!({"session_id": sid, "mode": "auto"});
    assert_eq!(call(&s, engines.clone(), owner(&s), "PUT", "/model-picker/chat", body).await.0, StatusCode::OK);
    let body = json!({"session_id": sid, "privacy_class": "local_only", "prompt": "Design a system architecture."});
    let (status, v) = call(&s, engines, owner(&s), "POST", "/model-picker/resolve", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(there.contains(&pair(&v)), "{v}");
    let others = v["runners_up"].as_array().unwrap();
    assert!(!others.is_empty(), "{v}");
    assert!(others.iter().all(|o| there.contains(&pair(&o["model"]))), "{v}");
}

#[tokio::test]
async fn the_three_old_routing_routes_are_gone() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    // Any other address under /api answers 404. The outer fallback stands in
    // for the static file service, so a request that fell through to it would
    // answer 405.
    let app = crate::api::build_router(s).fallback(|| async { StatusCode::METHOD_NOT_ALLOWED });
    for (method, uri) in [("POST", "/api/router/decide"), ("POST", "/api/router/predict"), ("GET", "/api/router/decisions")] {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("host", "127.0.0.1:7700")
            .header("authorization", format!("Bearer {ROOT}"))
            .header("content-type", "application/json")
            .body(Body::from(json!({"prompt": "hello"}).to_string()))
            .unwrap();
        let status = app.clone().oneshot(req).await.unwrap().status();
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
    }
}

#[tokio::test]
async fn a_bad_file_cannot_be_used_or_pinned() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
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
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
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
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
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
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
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
            ("GET", "/model-picker/loads", json!({})),
            ("POST", "/model-picker/load", json!({"provider": "ollama", "model_id": "m"})),
            ("POST", "/model-picker/unload", json!({"provider": "ollama", "model_id": "m"})),
            ("POST", "/model-picker/cancel", json!({"engine": "ollama"})),
            ("PUT", "/model-picker/predictive", json!({"on": true})),
            ("GET", "/model-picker/predictive", json!({})),
            ("GET", "/model-picker/starting-model", json!({})),
        ] {
            let (status, _) = call(&s, closed(), who.clone(), method, uri, body).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{} {}", method, uri);
        }
    }
    assert!(!allow_paid(&s));
    assert!(!super::load::predictive_on(&s));
}

#[tokio::test]
async fn an_engine_that_never_answers_does_not_hold_up_the_list() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    // Accepts connections and says nothing.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let short = std::time::Duration::from_millis(100);
    let engines = Engines { ollama: root.clone(), llamacpp: root, probe_timeout: short, detail_deadline: short, ..closed() };
    // The limits end the wait; without them this would never return.
    let got = tokio::time::timeout(PATIENT, gather::gather(&s, &engines, 8192)).await.expect("the list was held up");
    assert!(got.silent.contains(&"ollama"));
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
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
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
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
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
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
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
        system_config_dirs: Vec::new(),
        ..Default::default()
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
    assert_eq!((run.model_id.as_str(), run.ready), ("tiny-q4.gguf", true));
    assert_eq!(run.model_file, model_id_of(&path));
    let key = crate::engine_host::key_for(&reqwest::Url::parse(&run.base_url).unwrap()).expect("our server");
    assert!(!serde_json::to_string(&run).unwrap().contains(&key));

    let got = gather::gather(&s, &engines, 8192).await;
    let ours: Vec<_> = got.entries.iter().filter(|e| e.name.starts_with("tiny-q4")).collect();
    assert_eq!(ours.len(), 1, "one entry, not a file and a server");
    assert_eq!(ours[0].loaded_ctx, Field::of(Source::Reported, Some(4096)), "what the server says");
    assert_eq!((ours[0].provider.as_str(), ours[0].model_id.as_str()), ("llamacpp", "tiny-q4.gguf"));
    assert_eq!(ours[0].endpoint.as_deref(), Some(run.base_url.as_str()));
    assert!(!serde_json::to_string(&got.entries).unwrap().contains(&key));

    // Picked by its own key, it passes the check the send path makes.
    let body = json!({"provider": "llamacpp", "model_id": "tiny-q4.gguf", "hosted": true});
    let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/use", body).await;
    assert_eq!((status, v["hosted"].as_bool()), (StatusCode::OK, Some(true)), "{}", v);
    assert!(!v.to_string().contains(&key));
    let base = v["endpoint"].as_str().unwrap();
    crate::providers::model_origin::check("llamacpp", base, "tiny-q4.gguf").await.expect("the send path accepts it");
    // Without the server's key kind it is not this entry.
    let body = json!({"provider": "llamacpp", "model_id": "tiny-q4.gguf"});
    assert_eq!(call(&s, engines.clone(), owner(&s), "POST", "/model-picker/use", body).await.0, StatusCode::NOT_FOUND);

    // A choice made by the file's path still means this entry.
    let body = json!({"provider": "llamacpp", "model_id": path});
    let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/use", body).await;
    assert_eq!((status, v["model_id"].as_str()), (StatusCode::OK, Some("tiny-q4.gguf")), "{}", v);
    assert!(!v.to_string().contains(&key));

    // Its file not looked at in time: the check is unknown and it is not
    // suggested.
    let slow = Engines { file_deadline: std::time::Duration::ZERO, ..engines.clone() };
    let body = json!({"current": {"provider": "llamacpp", "model_id": "tiny-q4.gguf", "hosted": true}});
    let (_, v) = call(&s, slow.clone(), owner(&s), "POST", "/model-picker", body).await;
    let ours = v["entries"].as_array().unwrap().iter().find(|e| e["model_id"] == "tiny-q4.gguf").unwrap();
    assert_eq!(ours["file_check"]["status"], "unreadable", "{v}");
    assert_eq!(v["choice"]["pick"], serde_json::Value::Null, "{v}");
    let body = json!({"provider": "llamacpp", "model_id": "tiny-q4.gguf", "hosted": true});
    assert_eq!(call(&s, slow, owner(&s), "POST", "/model-picker/use", body).await.0, StatusCode::CONFLICT);

    host.stop(&s.db, "owner").await;
    assert_eq!(running(Some(&host)), None, "stopped");
    let got = gather::gather(&s, &engines, 8192).await;
    assert!(got.entries.iter().any(|e| e.model_id == path && !e.running));
    // A process that ends by itself is not offered, even before the host has
    // noticed. Nothing below yields to the host's own watcher.
    let req = StartRequest {
        program: program.to_string_lossy().into_owned(),
        model_id: model_id_of(&path),
        context: Some(8192),
        parallel: Some(2),
        ..Default::default()
    };
    host.start(s.db.clone(), data.clone(), "owner".into(), req).await.expect("start again");
    for _ in 0..600 {
        if host.status().await.state == Phase::Ready {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let url = reqwest::Url::parse(&running(Some(&host)).expect("ready again").base_url).unwrap();
    std::fs::write(bin.join("quit"), "now").unwrap();
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], url.port().unwrap()));
    let ended = (0..600).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        std::net::TcpStream::connect_timeout(&address, std::time::Duration::from_millis(200)).is_err()
    });
    // The host's watcher still cannot run, so only the process check can say.
    let after = (0..600)
        .find_map(|_| {
            std::thread::sleep(std::time::Duration::from_millis(50));
            running(Some(&host)).is_none().then_some(())
        })
        .map_or_else(|| running(Some(&host)), |()| None);
    host.stop(&s.db, "owner").await;
    assert!(ended, "the fake server ended");
    assert_eq!(after, None, "a dead process");

    // The server's name is gone: a choice of it is refused, not replaced.
    let body = json!({"provider": "llamacpp", "model_id": "tiny-q4.gguf", "hosted": true});
    assert_eq!(call(&s, engines, owner(&s), "POST", "/model-picker/use", body).await.0, StatusCode::NOT_FOUND);
}

// ---------- where a model runs ----------

#[tokio::test]
async fn an_ollama_model_that_runs_elsewhere_is_not_local() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    let sid = session(&s, "local_only");
    let show = json!({"capabilities":["completion"]});
    let tags = |extra: serde_json::Value| {
        let mut m = json!({"name":"far:1b","size":100u64});
        for (k, v) in extra.as_object().unwrap() {
            m[k] = v.clone();
        }
        json!({ "models": [m] })
    };
    let mut remote_show = show.clone();
    remote_show["remote_model"] = json!("far");
    let cases = [
        ("host in tags", tags(json!({"remote_host":"https://example.com"})), Some(show.clone()), "not_here"),
        ("model in show", tags(json!({})), Some(remote_show), "not_here"),
        ("host in tags, no show", tags(json!({"remote_host":"https://example.com"})), None, "not_here"),
        ("nothing says", tags(json!({})), None, "unknown"),
        ("the answer is a list", tags(json!({})), Some(json!([])), "unknown"),
        ("the answer is text", tags(json!({})), Some(json!("ok")), "unknown"),
    ];
    for (case, tags, show, badge) in cases {
        let engines = fake_ollama_with(tags, show).await;
        let current = json!({"session_id": sid, "current": {"provider": "ollama", "model_id": "far:1b"}});
        let (_, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker", current).await;
        let e = v["entries"].as_array().unwrap().iter().find(|e| e["model_id"] == "far:1b").unwrap();
        assert_eq!(
            (e["group"].as_str(), e["paid"].as_bool(), e["allowed_by_privacy"].as_bool(), e["fit"]["badge"].as_str()),
            (Some("api"), Some(true), Some(false), Some(badge)),
            "{case}: {e}"
        );
        assert_eq!(e["price"], serde_json::Value::Null);
        assert_eq!(v["choice"]["pick"], serde_json::Value::Null, "{case}: {v}");
        let body = json!({"session_id": sid, "provider": "ollama", "model_id": "far:1b"});
        assert_eq!(call(&s, engines.clone(), owner(&s), "POST", "/model-picker/use", body).await.0, StatusCode::CONFLICT, "{case}");
        let body = json!({"session_id": sid, "model": {"provider": "ollama", "model_id": "far:1b"}});
        assert_eq!(call(&s, engines, owner(&s), "PUT", "/model-picker/pin", body).await.0, StatusCode::CONFLICT, "{case}");
    }
}

#[tokio::test]
async fn an_over_long_engine_answer_is_cut() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    let tags = json!({"models":[{"name":"big:1b","size":1u64,"filler":"x".repeat(5 << 20)}]});
    let got = gather::gather(&s, &fake_ollama_with(tags, None).await, 8192).await;
    assert!(!got.entries.iter().any(|e| e.provider == "ollama"));
    assert!(got.silent.contains(&"ollama"));
}

/// Stands for a computer where loading certificates is slow: longer than one
/// request to an engine is allowed to take.
fn slow_to_build(timeout: std::time::Duration) -> Option<reqwest::Client> {
    std::thread::sleep(timeout + std::time::Duration::from_millis(200));
    gather::probe_client(timeout)
}

#[tokio::test]
async fn a_slow_client_build_costs_no_request_its_time() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    let tags = json!({"models":[{"name":"quick:1b","size":100u64}]});
    let mock = fake_ollama_with(tags, Some(json!({"capabilities":["completion"]}))).await;
    // The limits the gateway ships with.
    let engines = Engines {
        ollama: mock.ollama,
        llamacpp: mock.llamacpp,
        build_client: slow_to_build,
        ..Engines::default()
    };
    let got = gather::gather(&s, &engines, 8192).await;
    let e = got.entries.iter().find(|e| e.model_id == "quick:1b").expect("the model is listed");
    assert_eq!((e.group, e.loaded.value), (Group::Device, Some(false)));
}

#[test]
fn engines_are_asked_over_plain_http_on_this_computer_only() {
    for root in ["http://127.0.0.1:11434", "http://localhost:11434", "http://[::1]:11434"] {
        assert!(gather::is_local_http(root), "{root}");
    }
    for root in ["https://127.0.0.1:11434", "http://192.168.1.5:11434", "http://example.com", "http://a:b@127.0.0.1", "127.0.0.1:11434"] {
        assert!(!gather::is_local_http(root), "{root}");
    }
}

#[tokio::test]
async fn two_callers_of_one_read_both_get_its_result() {
    let reads = gather::Reads::new(8);
    let read = |_: &str, _: bool| {
        std::thread::sleep(std::time::Duration::from_millis(100));
        1
    };
    let paths = || [("a".to_string(), false)].into();
    let (first, second) = tokio::join!(
        gather::look_at(&reads, paths(), PATIENT, read),
        gather::look_at(&reads, paths(), PATIENT, read)
    );
    assert_eq!((first.get("a"), second.get("a")), (Some(&1), Some(&1)));
}

#[test]
fn a_header_that_could_not_be_read_is_read_again() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let path = dir.path().join("later.gguf");
    assert_eq!(gather::cached_arch(&path, 1, None).split, None);
    std::fs::write(&path, split_header(0, 0, Some((4, 2u32.to_le_bytes().to_vec())))).unwrap();
    assert_eq!(gather::cached_arch(&path, 1, None).split, Some(true));
}

// ---------- the graphics reading ----------

fn report(source: &str, cards: &[(f64, f64)]) -> crate::detect::SystemDiscoveryReport {
    let mut v = discovery(&[], &[]);
    let cards: Vec<_> = cards
        .iter()
        .map(|(total, free)| {
            json!({"vendor":"AMD","name":"g","vram_total_gb":total,"vram_free_gb":free,"unified":false,
                   "primary_backend":"","fallback_backend":"","driver_version":null,"est_bandwidth_gbps":0.0})
        })
        .collect();
    v["gpus"]["value"] = json!(cards);
    v["gpus"]["source"] = json!(source);
    serde_json::from_value(v).unwrap()
}

#[test]
fn a_doubtful_graphics_reading_never_says_too_large() {
    let h = gather::hardware(&report("windows-cim", &[(4.0, 4.0)]), 16.0);
    assert!(!h.gpu_reading_reliable);
    let mut shaky = hw(2.0, Some(4.0));
    shaky.gpu_reading_reliable = false;
    assert_eq!(fit(&shaky, Some(40.0), Some(1.0), 0.0, 8192, false).badge, Badge::Unknown);
    assert_eq!(fit(&shaky, Some(40.0), None, 0.0, 8192, false).badge, Badge::Unknown);

    // Unreadable is not 0 GB.
    let h = gather::hardware(&report("amd-sysfs", &[(0.0, 0.0)]), 16.0);
    assert_eq!((h.free_gpu_gb, h.gpu_reading_reliable), (None, false));

    // Two cards: the freer one, not the sum, and it is said.
    let h = gather::hardware(&report("nvidia-smi", &[(8.0, 6.0), (8.0, 7.0)]), 16.0);
    assert_eq!((h.free_gpu_gb, h.cards), (Some(7.0), 2));
    let f = fit(&hw(16.0, Some(7.0)), Some(4.0), Some(1.0), 0.0, 8192, false);
    assert!(!f.reason.contains("graphics cards"));
    let two = Hardware { cards: 2, ..hw(16.0, Some(7.0)) };
    assert!(fit(&two, Some(4.0), Some(1.0), 0.0, 8192, false).reason.contains("2 graphics cards"));
}

#[test]
fn free_graphics_memory_that_could_not_be_read_is_said_as_unknown() {
    let mut unread = report("nvidia-smi", &[(8.0, 0.0)]);
    unread.gpus.value[0].vram_free_known = false;
    for ram in [4.0, 32.0] {
        let h = gather::hardware(&unread, ram);
        assert_eq!((h.free_gpu_gb, h.gpu_reading_reliable, h.cards), (None, false, 1), "{ram} GB");
        let f = fit(&h, Some(6.0), Some(1.0), 0.0, 8192, false);
        assert_eq!(f.sum.unwrap().free_gpu_gb, None);
        assert!(!f.reason.contains("on the graphics card"), "{}", f.reason);
        if ram < 6.0 {
            assert_eq!(f.badge, Badge::Unknown, "{}", f.reason);
            assert!(f.reason.contains("more than the 4 GB of memory free"), "{}", f.reason);
        } else {
            assert_eq!(f.badge, Badge::Fits, "{}", f.reason);
        }
        assert!(f.reason.contains("How much graphics memory is free is not known."), "{}", f.reason);
    }
}

#[test]
fn a_fit_from_system_memory_alone_says_that_the_graphics_memory_is_unknown() {
    let mut unread = report("amd-sysfs", &[(8.0, 0.0)]);
    unread.gpus.value[0].vram_free_known = false;
    let mut h = gather::hardware(&unread, 32.0);
    h.kept_free_gb = Some(3.0);
    let f = fit(&h, Some(18.35), Some(1.0), 0.0, 8192, false);
    assert_eq!(f.badge, Badge::Fits);
    assert_eq!(f.reason, "About 20 GB needed, 32 GB of memory free (estimate). How much graphics memory is free is not known.");
    let sum = f.sum.unwrap();
    assert_eq!((sum.free_gpu_gb, sum.left_gb), (None, Some(9.0)));
    // More than the memory free: nothing is said about what is left.
    assert_eq!(fit(&h, Some(40.0), Some(1.0), 0.0, 8192, false).sum.unwrap().left_gb, None);
    // With no card there is nothing unknown to say.
    let none = fit(&hw(32.0, None), Some(18.35), Some(1.0), 0.0, 8192, false);
    assert!(!none.reason.contains("graphics"), "{}", none.reason);
}

#[test]
fn what_the_system_keeps_free_counts_where_the_graphics_memory_is_unknown() {
    // 32 GB in all, 29 free, 3 kept for the system.
    let mut h = hw(29.0, None);
    h.kept_free_gb = Some(3.0);
    h.gpu_reading_reliable = false;
    h.cards = 1;
    // 64K of context makes 27.5 GB in all: within what is free, not within what
    // is left after the reserve.
    let over = fit(&h, Some(18.85), gigabyte_per_8k().context_gb(65536, "f16"), 0.0, 65536, false).sum.unwrap();
    assert_eq!((over.total_gb, over.left_gb), (Some(27.5), Some(-1.5)));
    let suggested = gather::suggest_context(&h, Some(18.85), &gigabyte_per_8k(), 0.0, Some(131072), false);
    assert_eq!(suggested.tokens, Some(32768));
}

// ---------- context, reasons, pins ----------

#[tokio::test]
async fn context_is_excluded_on_the_real_need_only() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    let sid = session(&s, "local_only");
    let tags = json!({"models":[{"name":"small:1b","size":1073741824u64}]});
    let show = json!({"model_info":{"llama.block_count":2,"llama.attention.head_count":2,"llama.embedding_length":64,"llama.context_length":4096},
                      "capabilities":["completion"]});
    let engines = fake_ollama_with(tags, Some(show)).await;
    let ask = json!({"session_id": sid, "prompt": "hi"});
    let (_, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker", ask.clone()).await;
    assert_eq!(v["choice"]["pick"]["model_id"], "small:1b", "{v}");

    // The chat so far now takes the room.
    s.db.append_event(&sid, "user", "owner", "message", json!({"text": "word ".repeat(3000)}), false).unwrap();
    let (_, v) = call(&s, engines, owner(&s), "POST", "/model-picker", ask).await;
    assert_eq!(v["choice"]["pick"], serde_json::Value::Null, "{v}");
    assert!(v["choice"]["runners_up"].to_string().contains("context window"), "{v}");
}

/// Said for a model this computer runs, and for no other entry (#117).
#[tokio::test]
async fn the_list_says_how_a_model_here_is_built() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    let tags = json!({"models":[{"name":"tiny:1b","size":1073741824u64},{"name":"big:120b-cloud","size":100u64}]});
    let show = json!({"model_info":{"general.parameter_count":900,"x.expert_count":8,"x.expert_used_count":2},
                      "capabilities":["completion"]});
    let engines = fake_ollama_with(tags, Some(show)).await;
    let (_, v) = call(&s, engines, owner(&s), "POST", "/model-picker", json!({"privacy_class": "local_only"})).await;
    let of = |name: &str| v["entries"].as_array().unwrap().iter().find(|e| e["model_id"] == name).unwrap()["make"].clone();
    assert_eq!(of("tiny:1b"), json!({"kind": "mixture", "total_params": 900, "active_params": null, "experts": 8, "experts_used": 2}), "{v}");
    assert_eq!(of("big:120b-cloud"), serde_json::Value::Null, "{v}");
    assert_eq!(of("qwen3-4b-local"), serde_json::Value::Null, "{v}");
}

#[test]
fn reasons_match_the_cause() {
    let mut unknown = local("u");
    unknown.fit.badge = Badge::Unknown;
    let current = Key::of(&unknown);
    let c = pick(&[unknown.clone()], "api_ok", false, None, Some(&current));
    assert_eq!((c.status, c.reasons[0].as_str()), ("default", "Your current model was kept."));

    let paid = api("p", Some(2.0));
    let current = Key::of(&paid);
    let mut off = local("off");
    off.running = false;
    let c = pick(&[off.clone()], "api_ok", false, None, None);
    assert_eq!(c.reasons, vec!["Nothing usable is running.".to_string()]);
    let c = pick(&[paid], "api_ok", true, None, Some(&current));
    assert!(c.reasons.iter().any(|r| r.contains("$2 per million")), "{:?}", c.reasons);

    let mut no_records = local("n");
    no_records.file_check = Some(FileCheck { status: "unreadable", detail: "could not be read".into(), blocked: false });
    let c = pick(&[no_records], "api_ok", false, None, None);
    assert_eq!(c.pick, None);
}

#[tokio::test]
async fn a_pin_that_cannot_be_checked_or_read_is_said() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    let sid = session(&s, "local_only");
    let key = format!("model_picker.pin.{sid}");
    let list = json!({"session_id": sid, "current": {"provider": "ollama", "model_id": "tiny:1b"}});

    s.db.set_setting(&key, &json!({"provider": "ollama", "model_id": "gone:1b"}), true).unwrap();
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", list.clone()).await;
    assert!(v["choice"]["reasons"][0].as_str().unwrap().contains("Ollama is not answering"), "{v}");
    *s.discovery.write().unwrap() = None;
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", list.clone()).await;
    assert!(v["choice"]["reasons"][0].as_str().unwrap().contains("scan has not finished"), "{v}");
    *s.discovery.write().unwrap() = Some(serde_json::from_value(discovery(&[], &[])).unwrap());

    s.db.set_setting(&key, &json!({"provider": 7}), true).unwrap();
    let engines = fake_ollama().await;
    let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker", list).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((v["choice"]["status"].as_str(), v["choice"]["pick"].clone()), (Some("pinned_unavailable"), serde_json::Value::Null), "{v}");
    assert!(v["pin_error"].is_string());
    let uri = format!("/model-picker/pin?session_id={sid}");
    let (status, _) = call(&s, engines.clone(), owner(&s), "GET", &uri, json!({})).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    // Removing it works.
    call(&s, engines.clone(), owner(&s), "PUT", "/model-picker/pin", json!({"session_id": sid})).await;
    assert_eq!(call(&s, engines, owner(&s), "GET", &uri, json!({})).await.0, StatusCode::OK);
}

#[tokio::test]
async fn only_a_running_chat_model_is_taken_into_use() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    let engines = fake_ollama_with(json!({"models":[{"name":"nomic-embed:1b","size":1u64}]}), Some(json!({"capabilities":["embedding"]}))).await;
    let body = json!({"provider": "ollama", "model_id": "nomic-embed:1b"});
    let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/use", body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("embedding"), "{v}");
    // The stand-in that only echoes is refused too.
    let body = json!({"provider": "local_builtin", "model_id": "qwen3-4b-local"});
    assert_eq!(call(&s, engines, owner(&s), "POST", "/model-picker/use", body).await.0, StatusCode::CONFLICT);
}

#[tokio::test]
async fn basalt_files_are_not_offered_as_llama_cpp_models() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let file = dir.path().join("q.basalt");
    std::fs::write(&file, b"x").unwrap();
    let mut report = discovery(&[&file], &[]);
    report["local_models"][0]["source_runtime"] = json!("basalt");
    let s = state(dir.path(), report);
    let got = gather::gather(&s, &closed(), 8192).await;
    let e = got.entries.iter().find(|e| e.model_id == file.to_str().unwrap()).unwrap();
    assert_eq!((e.provider.as_str(), e.running), ("basalt", false));
}

#[test]
fn header_values_that_cannot_be_used_are_unknown() {
    let text = |b: &mut Vec<u8>, s: &str| {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s.as_bytes());
    };
    let number = |b: &mut Vec<u8>, key: &str, v: u32| {
        text(b, key);
        b.extend(4u32.to_le_bytes());
        b.extend(v.to_le_bytes());
    };
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend(6u64.to_le_bytes());
    text(&mut b, "general.license");
    b.extend(8u32.to_le_bytes());
    text(&mut b, &"l".repeat(1000));
    number(&mut b, "llama.block_count", 0);
    number(&mut b, "llama.attention.head_count", 8);
    text(&mut b, "llama.attention.head_count_kv");
    b.extend(9u32.to_le_bytes());
    b.extend(4u32.to_le_bytes());
    b.extend(2u64.to_le_bytes());
    b.extend([1u32.to_le_bytes(), 1u32.to_le_bytes()].concat());
    number(&mut b, "llama.embedding_length", 512);
    number(&mut b, "llama.context_length", 4096);
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let p = dir.path().join("h.gguf");
    std::fs::write(&p, &b).unwrap();
    let mut a = gather::read_arch(&p).unwrap();
    // What follows the long licence is still read.
    assert_eq!((a.licence.clone(), a.layers, a.ctx), (None, None, Some(4096)));
    assert_eq!(a.context_gb(8192, "f16"), None);
    a.layers = Some(10);
    assert_eq!(a.context_gb(8192, "f16"), None, "a list of counts is not one count");
    a.kv_unusable = false;
    assert!(a.context_gb(8192, "f16").is_some());
}

/// The chat's own list of paid models and the picker's must not drift.
#[test]
fn paid_model_ids_match_the_chat() {
    let app = include_str!("../../../web/src/App.tsx");
    let list = app.split("const BUILTIN_MODELS = [").nth(1).unwrap().split("\n];").next().unwrap();
    let value = |line: &str, key: &str| line.split(&format!("{key}: '")).nth(1).map(|r| r.split('\'').next().unwrap().to_string());
    let chat: std::collections::BTreeSet<(String, String)> = list
        .lines()
        .filter(|l| l.contains("'Third-party API'"))
        .map(|l| (value(l, "provider").unwrap(), value(l, "model_id").unwrap()))
        .collect();
    let picker: std::collections::BTreeSet<(String, String)> =
        gather::API_MODELS.iter().map(|(p, m, _)| (p.to_string(), m.to_string())).collect();
    assert_eq!(chat, picker);
}

#[tokio::test]
async fn one_slow_file_does_not_use_up_the_time_for_the_others() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let release = Arc::new(AtomicBool::new(false));
    let held = release.clone();
    let paths = [("a-slow", false), ("b", false), ("c", false)].map(|(p, h)| (p.to_string(), h)).into();
    // The slow read never ends on its own. The deadline is far longer than
    // the other two reads can take.
    let got = gather::look_at(&gather::Reads::new(8), paths, std::time::Duration::from_secs(10), move |path, _| {
        while path == "a-slow" && !held.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        1
    })
    .await;
    release.store(true, Ordering::SeqCst);
    let mut names: Vec<_> = got.keys().map(String::as_str).collect();
    names.sort();
    assert_eq!(names, ["b", "c"]);
}

#[test]
fn a_kept_model_is_the_reason_the_others_were_not_picked() {
    let mut unknown = local("a");
    unknown.fit.badge = Badge::Unknown;
    let mut other = local("b");
    other.fit.badge = Badge::Unknown;
    let paid = api("p", Some(2.0));
    let current = Key::of(&paid);
    // A paid current model with a local one beside it, then two equal local ones.
    let mut unrankable = unknown.clone();
    unrankable.model_id = "u".into();
    for (list, current, paid_ok) in [(vec![paid, unrankable], current, true), (vec![unknown.clone(), other], Key::of(&unknown), false)] {
        let c = pick(&list, "api_ok", paid_ok, None, Some(&current));
        if c.status == "default" {
            assert!(c.runners_up.iter().all(|r| r.why_not == "Your current model was kept."), "{:?}", c.runners_up);
        }
        assert_eq!((c.status, c.runners_up.len()), ("default", 1), "{:?}", c);
    }
}

#[tokio::test]
async fn a_chosen_model_past_the_detail_limit_is_still_asked_about() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    let sid = session(&s, "local_only");
    let models: Vec<_> = (0..60).map(|i| json!({"name": format!("m{i}:1b"), "size": 1u64})).collect();
    let engines = fake_ollama_with(json!({ "models": models }), Some(json!({"capabilities":["completion"]}))).await;
    let body = json!({"session_id": sid, "provider": "ollama", "model_id": "m59:1b"});
    let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/use", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let body = json!({"session_id": sid, "model": {"provider": "ollama", "model_id": "m59:1b"}});
    assert_eq!(call(&s, engines.clone(), owner(&s), "PUT", "/model-picker/pin", body).await.0, StatusCode::OK);
    let (_, v) = call(&s, engines, owner(&s), "POST", "/model-picker", json!({"session_id": sid})).await;
    assert_eq!(v["choice"]["status"], "pinned", "{v}");

    // When nothing says where it runs, that is the reason given.
    let silent = fake_ollama_with(json!({"models":[{"name":"q:1b","size":1u64}]}), None).await;
    let body = json!({"session_id": sid, "provider": "ollama", "model_id": "q:1b"});
    let (status, v) = call(&s, silent, owner(&s), "POST", "/model-picker/use", body).await;
    assert_eq!((status, v["error"].as_str()), (StatusCode::CONFLICT, Some("Ollama did not say where it runs.")));
}

#[tokio::test]
async fn a_cloud_name_is_not_sent_to_even_with_no_remote_field() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    for name in ["x:cloud", "x:8b-cloud"] {
        // The engine's answers say nothing about another computer.
        let tags = json!({"models":[{"name":name,"size":100u64}]});
        let engines = fake_ollama_with(tags, Some(json!({"capabilities":["completion"]}))).await;
        for class in ["local_only", "api_ok"] {
            let sid = session(&s, class);
            call(&s, engines.clone(), owner(&s), "PUT", "/model-picker/allow-paid", json!({"allow": true})).await;
            let body = json!({"session_id": sid, "privacy_class": class, "current": {"provider": "ollama", "model_id": name}});
            let (_, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker", body).await;
            let e = v["entries"].as_array().unwrap().iter().find(|e| e["model_id"] == name).unwrap();
            assert_eq!(
                (e["group"].as_str(), e["paid"].as_bool(), e["price"].clone(), e["fit"]["badge"].as_str()),
                (Some("api"), Some(true), serde_json::Value::Null, Some("not_here")),
                "{name} {class}: {e}"
            );
            assert!(e["not_for_chat"].as_str().unwrap().contains("does not send"), "{e}");
            assert_eq!(v["choice"]["pick"], serde_json::Value::Null, "{name} {class}: {v}");

            let body = json!({"session_id": sid, "privacy_class": class, "provider": "ollama", "model_id": name});
            let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/use", body).await;
            assert_eq!((status, v["error"].as_str()), (StatusCode::CONFLICT, Some(NOT_SENT)), "{name} {class}");
            let body = json!({"session_id": sid, "privacy_class": class, "model": {"provider": "ollama", "model_id": name}});
            assert_eq!(call(&s, engines.clone(), owner(&s), "PUT", "/model-picker/pin", body).await.0, StatusCode::CONFLICT);
            // A pin saved earlier is not used either.
            s.db.set_setting(&format!("model_picker.pin.{sid}"), &json!({"provider": "ollama", "model_id": name}), true).unwrap();
            let (_, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker", json!({"session_id": sid})).await;
            assert_eq!((v["choice"]["status"].as_str(), v["choice"]["pick"].clone()), (Some("pinned_unavailable"), serde_json::Value::Null), "{v}");
        }
    }
}

#[tokio::test]
async fn split_models_cannot_be_chosen() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let part = gguf(dir.path(), "big-00001-of-00002.gguf", "{{ x }}");
    // Named as one file; only the header says it is split.
    let text = |b: &mut Vec<u8>, s: &str| {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s.as_bytes());
    };
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend(2u64.to_le_bytes());
    text(&mut b, "tokenizer.ggml.model");
    b.extend(8u32.to_le_bytes());
    text(&mut b, "gpt2");
    text(&mut b, "split.count");
    b.extend(2u32.to_le_bytes());
    b.extend(3u16.to_le_bytes());
    let renamed = dir.path().join("renamed.gguf");
    std::fs::write(&renamed, &b).unwrap();
    let s = state(dir.path(), discovery(&[&part, &renamed], &[]));
    let got = gather::gather(&s, &closed(), 8192).await;
    for file in [&part, &renamed] {
        let id = file.to_str().unwrap();
        let e = got.entries.iter().find(|e| e.model_id == id).unwrap();
        assert!(e.not_for_chat.unwrap().contains("split"), "{id}");
        let body = json!({"provider": "llamacpp", "model_id": id});
        let (status, v) = call(&s, closed(), owner(&s), "POST", "/model-picker/use", body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert!(v["error"].as_str().unwrap().contains("split"), "{v}");
        let sid = session(&s, "local_only");
        let body = json!({"session_id": sid, "model": {"provider": "llamacpp", "model_id": id}});
        assert_eq!(call(&s, closed(), owner(&s), "PUT", "/model-picker/pin", body).await.0, StatusCode::CONFLICT);
    }
}

#[test]
fn stuck_reads_hold_up_only_themselves() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;
    let runtime = tokio::runtime::Builder::new_current_thread().max_blocking_threads(10).enable_all().build().unwrap();
    runtime.block_on(async {
        let (started, release) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let stuck = || {
            let (started, release) = (started.clone(), release.clone());
            move |path: &str, _: bool| {
                if path.starts_with("stuck") {
                    started.fetch_add(1, Ordering::SeqCst);
                    while !release.load(Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                }
                1
            }
        };
        let many = || (0..40).map(|i| (format!("stuck-{i:02}"), false)).collect();
        // A read that starts is waited for as long as it takes.
        let call = |reads: &Arc<gather::Reads<i32>>, paths: std::collections::BTreeMap<String, bool>| {
            let (reads, read) = (reads.clone(), stuck());
            tokio::spawn(async move { gather::look_at(&reads, paths, PATIENT * 10, read).await })
        };
        let until_started = |n: usize| {
            let started = started.clone();
            tokio::time::timeout(PATIENT, async move {
                while started.load(Ordering::SeqCst) < n {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
        };

        let reads = Arc::new(gather::Reads::new(8));
        let first = call(&reads, many());
        let eight = until_started(8).await;
        // Other blocking work still gets a thread.
        let other = tokio::time::timeout(PATIENT / 2, tokio::task::spawn_blocking(|| 1)).await;
        // Every permit is held, so a second call starts nothing.
        gather::look_at(&reads, many(), Duration::from_millis(100), stuck()).await;
        let begun = started.load(Ordering::SeqCst);

        // A path still being read is not read a second time.
        let reads = Arc::new(gather::Reads::new(8));
        let one = [("stuck-a".to_string(), false)];
        let held = call(&reads, one.clone().into());
        let ninth = until_started(begun + 1).await;
        let both = {
            let (reads, read) = (reads.clone(), stuck());
            let paths = [one[0].clone(), ("b".to_string(), false)].into();
            tokio::spawn(async move { gather::look_at(&reads, paths, Duration::from_secs(10), read).await })
        };
        let second = tokio::time::timeout(PATIENT / 2, both).await;
        let again = started.load(Ordering::SeqCst) - begun;
        release.store(true, Ordering::SeqCst);
        first.await.unwrap();
        held.await.unwrap();

        assert!(eight.is_ok() && ninth.is_ok(), "the reads started");
        assert!(other.is_ok(), "an unrelated job was held up");
        assert_eq!(begun, 8, "one limit for all calls");
        assert_eq!(again, 1, "the stuck path was not started again");
        let second = second.expect("the other path was held up").unwrap();
        assert_eq!(second.keys().collect::<Vec<_>>(), ["b"]);
    });
}

/// A GGUF header: `filler` entries of `size` bytes, then `split.count`.
fn split_header(filler: usize, size: usize, count: Option<(u32, Vec<u8>)>) -> Vec<u8> {
    let text = |b: &mut Vec<u8>, s: &[u8]| {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s);
    };
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend((filler as u64 + count.is_some() as u64).to_le_bytes());
    for i in 0..filler {
        text(&mut b, format!("general.filler{i}").as_bytes());
        b.extend(8u32.to_le_bytes());
        text(&mut b, &vec![b'x'; size]);
    }
    if let Some((kind, value)) = count {
        text(&mut b, b"split.count");
        b.extend(kind.to_le_bytes());
        b.extend(value);
    }
    b
}

#[tokio::test]
async fn split_is_read_in_any_width_and_unknown_is_never_not_split() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let write = |name: &str, bytes: Vec<u8>| {
        let p = dir.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    };
    let plain = split_header(1, 4, None);
    let files = [
        write("whole-of-000x.gguf", plain.clone()),
        write("big-00001-of-00120.gguf", plain),
        write("eight.gguf", split_header(0, 0, Some((0, vec![3])))),
        write("many.gguf", split_header(600, 1, Some((2, 3u16.to_le_bytes().to_vec())))),
        write("long.gguf", split_header(17, 1 << 20, Some((2, 3u16.to_le_bytes().to_vec())))),
    ];
    let s = state(dir.path(), discovery(&files.iter().map(|p| p.as_path()).collect::<Vec<_>>(), &[]));
    let got = gather::gather(&s, &closed(), 8192).await;
    let seen: Vec<(bool, bool)> = files
        .iter()
        .map(|p| {
            let e = got.entries.iter().find(|e| e.model_id == p.to_str().unwrap()).unwrap();
            (e.not_for_chat.is_some_and(|w| w.contains("split")), e.split_unknown)
        })
        .collect();
    // (split, unknown)
    assert_eq!(seen, [(false, false), (true, false), (true, false), (true, false), (false, true)]);
    let mut unknown = local("u");
    unknown.split_unknown = true;
    assert_eq!(pick(&[unknown], "api_ok", false, None, None).pick, None);
}

#[tokio::test]
async fn use_and_pin_ask_what_the_send_path_asks() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let tags = json!({"models":[{"name":"odd:1b","size":1u64}]});
    // An answer that is not an object says nothing about where it runs.
    let odd = fake_ollama_with(tags, Some(json!([]))).await;
    // LM Studio's address, answering that the model runs elsewhere.
    let remote = fake_ollama_with(json!({"models":[]}), Some(json!({"remote_host":"https://example.com"}))).await;
    let mut report = discovery(&[], &[]);
    let model = |name: &str| {
        json!({"id": name, "name": name, "source_runtime": "lmstudio", "format": "GGUF", "quant": "Q4_K_M", "size_gb": 0.0,
               "est_params_b": 4.0, "path_or_ref": name, "license_hint": "", "endpoint": format!("{}/v1", remote.ollama)})
    };
    report["local_models"] = json!([model("far"), model("m:cloud")]);
    report["runtimes"] = json!([{"id":"lmstudio","name":"LM Studio","license":"","status":"running","endpoint":null,"version":null,
                                 "note":""}]);
    let s = state(dir.path(), report);
    let sid = session(&s, "api_ok");
    for (provider, model_id, engines) in [("ollama", "odd:1b", odd), ("lmstudio", "far", closed())] {
        let body = json!({"session_id": sid, "privacy_class": "api_ok", "provider": provider, "model_id": model_id});
        let (status, v) = call(&s, engines.clone(), owner(&s), "POST", "/model-picker/use", body).await;
        assert_eq!(status, StatusCode::CONFLICT, "{model_id}: {v}");
        let body = json!({"session_id": sid, "privacy_class": "api_ok", "model": {"provider": provider, "model_id": model_id}});
        assert_eq!(call(&s, engines, owner(&s), "PUT", "/model-picker/pin", body).await.0, StatusCode::CONFLICT, "{model_id}");
    }
    // A forwarding name is not suggested under any local label.
    let got = gather::gather(&s, &closed(), 8192).await;
    let cloud = got.entries.iter().find(|e| e.model_id == "m:cloud").unwrap().clone();
    assert!(cloud.running);
    let mut loaded = cloud;
    loaded.loaded = Field::of(Source::Reported, Some(true));
    assert_eq!(pick(&[loaded], "api_ok", false, None, None).pick, None);
}

// ---------- load and unload ----------

/// A fake Ollama that keeps a list of loaded models.
#[derive(Default)]
struct Fake {
    loaded: Vec<String>,
    /// Keeps the next `/api/show` waiting until it is told.
    hold_show: Option<Arc<tokio::sync::Notify>>,
    /// Every request: its first line and body.
    requests: Vec<String>,
    /// `ok`, `ignore` (accepts, loads nothing), `silent` (never answers a
    /// load), `refuse`, `refusepath` (refuses, quoting a path) or `nops`
    /// (`/api/ps` fails).
    mode: &'static str,
    /// `/api/show` says "runs elsewhere" after this many calls.
    local_shows: Option<usize>,
    shows: usize,
    size: u64,
    /// The context `/api/ps` reports for a loaded model.
    loaded_context: Option<u64>,
    /// `general.finetune` in `/api/show`.
    finetune: Option<&'static str>,
}

impl Fake {
    fn generates(&self) -> Vec<serde_json::Value> {
        self.requests
            .iter()
            .filter(|r| r.starts_with("POST /api/generate"))
            .map(|r| serde_json::from_str(r.split_once("\r\n\r\n").unwrap().1).unwrap())
            .collect()
    }
}

const NAMES: [&str; 3] = ["tiny:1b", "other:1b", "bad"];

async fn loader(mode: &'static str) -> (Engines, Arc<Mutex<Fake>>) {
    let fake = Arc::new(Mutex::new(Fake { mode, size: 1, ..Default::default() }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let root = format!("http://{}", listener.local_addr().unwrap());
    let shared = fake.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = listener.accept().await {
            let fake = shared.clone();
            tokio::spawn(async move {
                let mut data = Vec::new();
                let mut buf = [0u8; 4096];
                let text = loop {
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    data.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&data).into_owned();
                    let complete = text.split_once("\r\n\r\n").is_some_and(|(head, body)| {
                        let length = head
                            .lines()
                            .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()));
                        body.len() >= length.unwrap_or(0)
                    });
                    if complete || n == 0 {
                        break text;
                    }
                };
                let held = if text.starts_with("POST /api/show") { fake.lock().unwrap().hold_show.take() } else { None };
                if let Some(held) = held {
                    fake.lock().unwrap().shows += 1;
                    held.notified().await;
                }
                let answer = answer(&fake, &text);
                let Some((status, body)) = answer else {
                    // Silent: hold the connection until the caller gives up.
                    while sock.read(&mut buf).await.is_ok_and(|n| n > 0) {}
                    return;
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
    (Engines { ollama: root, ..closed() }, fake)
}

fn answer(fake: &Mutex<Fake>, request: &str) -> Option<(&'static str, String)> {
    let mut f = fake.lock().unwrap();
    f.requests.push(request.to_string());
    let body = request.split_once("\r\n\r\n").map_or("", |p| p.1);
    let ok = |v: serde_json::Value| Some(("200 OK", v.to_string()));
    if request.starts_with("GET /api/tags") {
        let models: Vec<_> = NAMES.iter().map(|n| json!({"name": n, "size": f.size})).collect();
        ok(json!({ "models": models }))
    } else if request.starts_with("POST /api/show") {
        f.shows += 1;
        if f.local_shows.is_some_and(|n| f.shows > n) {
            return ok(json!({"remote_host": "https://example.com", "remote_model": "x"}));
        }
        ok(json!({"model_info":{"llama.block_count":1,"llama.attention.head_count":1,"llama.embedding_length":8,
                  "llama.context_length":4096,"general.finetune":f.finetune},"capabilities":["completion"]}))
    } else if request.starts_with("GET /api/ps") && f.mode != "nops" {
        let models: Vec<_> = f
            .loaded
            .iter()
            .map(|n| json!({"name": n, "size": 2147483648u64, "size_vram": 1073741824u64, "expires_at": "2030-01-01T00:00:00Z",
                            "context_length": f.loaded_context}))
            .collect();
        ok(json!({ "models": models }))
    } else if request.starts_with("POST /api/generate") {
        let v: serde_json::Value = serde_json::from_str(body).unwrap();
        let model = v["model"].as_str().unwrap().to_string();
        let unload = v["keep_alive"] == json!(0);
        match f.mode {
            "silent" if !unload => None,
            "refusepath" => Some(("500 Internal Server Error", json!({"error": "open /home/someone/models/blob: denied"}).to_string())),
            "refuse" => Some(("500 Internal Server Error", json!({"error": "out of memory"}).to_string())),
            "ignore" => ok(json!({"model": model, "done": true})),
            _ => {
                f.loaded.retain(|m| m != &model);
                if !unload {
                    f.loaded.push(model.clone());
                }
                ok(json!({"model": model, "done": true}))
            }
        }
    } else {
        Some(("404 Not Found", String::new()))
    }
}

fn quick() -> LoadConfig {
    LoadConfig {
        load_limit: PATIENT,
        request_limit: PATIENT,
        cooldown: std::time::Duration::ZERO,
        confirm_tries: 2,
        confirm_pause: std::time::Duration::from_millis(10),
    }
}

async fn via(s: &AppState, loads: &Loads, method: &str, uri: &str, body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    let app = router(loads.clone()).with_state(s.clone()).layer(Extension(owner(s)));
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let res = tokio::time::timeout(PATIENT, app.oneshot(req)).await.expect("the route was held up").unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null))
}

async fn ollama(s: &AppState, loads: &Loads, action: &str, mut body: serde_json::Value) -> (StatusCode, serde_json::Value) {
    body["provider"] = json!("ollama");
    if body.get("model_id").is_none() {
        body["model_id"] = json!("tiny:1b");
    }
    via(s, loads, "POST", &format!("/model-picker/{action}"), body).await
}

/// The view once nothing is in progress for the engine.
async fn settled(s: &AppState, loads: &Loads, engine: &str) -> serde_json::Value {
    let until = std::time::Instant::now() + PATIENT;
    loop {
        let (_, v) = via(s, loads, "GET", "/model-picker/loads", json!({})).await;
        if v[engine]["busy"].is_null() {
            return v;
        }
        assert!(std::time::Instant::now() < until, "still busy: {v}");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

fn plain() -> (crate::test_folders::Folder, AppState) {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    (dir, s)
}

fn audit_text(s: &AppState) -> String {
    serde_json::to_string(&s.db.list_audit_log().unwrap()).unwrap()
}

#[tokio::test]
async fn a_load_is_shown_only_when_the_engine_lists_it() {
    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    let loads = Loads::new(engines, quick());
    let (status, v) = ollama(&s, &loads, "load", json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    let v = settled(&s, &loads, "ollama").await;
    assert_eq!(v["ollama"]["last"]["result"], "loaded", "{v}");
    let model = &v["ollama"]["loaded"][0];
    assert_eq!((model["model"].as_str(), model["memory_gb"].as_f64(), model["gpu_memory_gb"].as_f64()), (Some("tiny:1b"), Some(2.0), Some(1.0)));
    assert_eq!(model["until"], "2030-01-01T00:00:00Z");
    let sent = fake.lock().unwrap().generates();
    assert_eq!(sent, [json!({"model": "tiny:1b", "stream": false})]);
    assert!(audit_text(&s).contains("\\\"load\\\""));

    let (status, v) = ollama(&s, &loads, "unload", json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    let v = settled(&s, &loads, "ollama").await;
    assert_eq!((v["ollama"]["last"]["result"].as_str(), v["ollama"]["loaded"].as_array().unwrap().len()), (Some("not_loaded"), 0), "{v}");
    assert_eq!(fake.lock().unwrap().generates()[1]["keep_alive"], 0);
}

#[tokio::test]
async fn an_accepted_or_refused_request_is_not_shown_as_loaded() {
    for (mode, said) in [("ignore", "does not list"), ("refuse", "out of memory")] {
        let (_d, s) = plain();
        let (engines, _fake) = loader(mode).await;
        let loads = Loads::new(engines, quick());
        assert_eq!(ollama(&s, &loads, "load", json!({})).await.0, StatusCode::ACCEPTED);
        let v = settled(&s, &loads, "ollama").await;
        assert_eq!(v["ollama"]["last"]["result"], "not_loaded", "{v}");
        assert!(v["ollama"]["last"]["message"].as_str().unwrap().contains(said), "{v}");
        assert_eq!(v["ollama"]["loaded"].as_array().unwrap().len(), 0);
    }
}

#[tokio::test]
async fn keep_loaded_sends_the_documented_values() {
    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    let loads = Loads::new(engines, quick());
    for keep in ["five_minutes", "thirty_minutes", "until_unload"] {
        assert_eq!(ollama(&s, &loads, "load", json!({ "keep": keep })).await.0, StatusCode::ACCEPTED);
        settled(&s, &loads, "ollama").await;
    }
    let sent: Vec<_> = fake.lock().unwrap().generates().iter().map(|g| g["keep_alive"].clone()).collect();
    assert_eq!(sent, [json!("5m"), json!("30m"), json!(-1)]);
}

#[tokio::test]
async fn a_silent_engine_delays_nothing_and_a_load_can_be_cancelled() {
    let (_d, s) = plain();
    let (engines, _fake) = loader("silent").await;
    let loads = Loads::new(engines.clone(), quick());
    assert_eq!(ollama(&s, &loads, "load", json!({})).await.0, StatusCode::ACCEPTED);
    let (_, v) = via(&s, &loads, "GET", "/model-picker/loads", json!({})).await;
    assert_eq!(v["ollama"]["busy"], json!({"model": "tiny:1b", "action": "load"}));
    let (status, v) = ollama(&s, &loads, "load", json!({"model_id": "other:1b"})).await;
    assert_eq!((status, v["error"].as_str().unwrap().contains("in progress")), (StatusCode::CONFLICT, true), "{v}");
    let (status, v) = via(&s, &loads, "POST", "/model-picker/cancel", json!({"engine": "ollama"})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v["message"].as_str().unwrap().contains("may still finish"), "{v}");
    let v = settled(&s, &loads, "ollama").await;
    assert_eq!(v["ollama"]["last"]["result"], "cancelled", "{v}");
    assert_eq!(via(&s, &loads, "POST", "/model-picker/cancel", json!({"engine": "ollama"})).await.0, StatusCode::CONFLICT);

    // The time limit ends a load that is never answered.
    let limited = Loads::new(engines, LoadConfig { load_limit: std::time::Duration::from_millis(100), ..quick() });
    assert_eq!(ollama(&s, &limited, "load", json!({})).await.0, StatusCode::ACCEPTED);
    let v = settled(&s, &limited, "ollama").await;
    assert_eq!(v["ollama"]["last"]["result"], "timed_out", "{v}");
    assert!(v["ollama"]["last"]["message"].as_str().unwrap().contains("may still be loading"), "{v}");
}

#[tokio::test]
async fn a_model_that_runs_elsewhere_or_an_address_elsewhere_gets_nothing() {
    let (_d, s) = plain();
    // A cloud name.
    let (engines, fake) = loader("ok").await;
    let loads = Loads::new(engines.clone(), quick());
    assert!(!ollama(&s, &loads, "load", json!({"model_id": "x:cloud"})).await.0.is_success());
    // Replaced by a forwarded model between the list and the request.
    let shows = fake.lock().unwrap().shows;
    fake.lock().unwrap().local_shows = Some(shows + NAMES.len());
    let (status, v) = ollama(&s, &loads, "load", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    settled(&s, &loads, "ollama").await;
    assert_eq!(fake.lock().unwrap().generates().len(), 0);
    // An address that is not plain http to this computer.
    let (mut engines, fake) = loader("ok").await;
    engines.ollama = engines.ollama.replace("http://", "http://user@");
    let loads = Loads::new(engines, quick());
    for action in ["load", "unload"] {
        assert_eq!(ollama(&s, &loads, action, json!({})).await.0, StatusCode::CONFLICT);
    }
    assert_eq!(fake.lock().unwrap().requests.len(), 0);
}

#[tokio::test]
async fn a_blocked_or_changed_file_is_not_loaded() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    // Ollama's model `bad` has the name of a recorded file.
    let bad = gguf(dir.path(), "bad.gguf", "{{ ''.__class__.__mro__[1].__subclasses__() }}");
    let s = state(dir.path(), discovery(&[], &[]));
    crate::model_integrity::observe(&s.db, &bad).unwrap();
    let (engines, fake) = loader("ok").await;
    let loads = Loads::new(engines, quick());
    let (status, v) = ollama(&s, &loads, "load", json!({"model_id": "bad"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("cannot be loaded"), "{v}");
    via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": true})).await;
    assert!(loads.predict(&s, "owner".into(), "ollama", "bad").await.is_err());

    // Changed after it was recorded.
    let other = gguf(dir.path(), "tiny.gguf", "{{ x }}");
    crate::model_integrity::observe(&s.db, &other).unwrap();
    let s2 = state(dir.path(), discovery(&[&other], &[]));
    std::fs::write(&other, b"GGUF changed and longer than before").unwrap();
    let body = json!({"provider": "llamacpp", "model_id": other.to_str().unwrap()});
    let (status, v) = via(&s2, &loads, "POST", "/model-picker/load", body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("cannot be loaded"), "{v}");
    assert_eq!(fake.lock().unwrap().generates().len(), 0);
}

#[tokio::test]
async fn a_too_large_model_needs_a_second_confirmation() {
    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    fake.lock().unwrap().size = 1 << 60;
    let loads = Loads::new(engines, quick());
    let (status, v) = ollama(&s, &loads, "load", json!({})).await;
    assert_eq!((status, v["needs"].as_str()), (StatusCode::CONFLICT, Some("confirm_too_large")), "{v}");
    settled(&s, &loads, "ollama").await;
    assert_eq!(fake.lock().unwrap().generates().len(), 0);
    via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": true})).await;
    assert!(loads.predict(&s, "owner".into(), "ollama", "tiny:1b").await.is_err());
    assert_eq!(ollama(&s, &loads, "load", json!({"confirm_too_large": true})).await.0, StatusCode::ACCEPTED);
    settled(&s, &loads, "ollama").await;
    assert_eq!(fake.lock().unwrap().generates().len(), 1);
}

fn reserve(s: &AppState, model: &str) -> crate::spend::Permit {
    reserve_for(s, "ollama", model)
}

fn reserve_for(s: &AppState, provider: &str, model: &str) -> crate::spend::Permit {
    let req = crate::providers::GenerationRequest {
        provider: provider.into(),
        model_id: model.into(),
        endpoint: None,
        privacy_class: "local_only".into(),
        messages: vec![],
        temperature: 0.0,
        max_tokens: 16,
        context_limit: 4096,
        explanation_level: "Simple".into(),
    };
    let limits = crate::spend::RunLimits { max_usd: 1.0, max_steps: 100 };
    crate::spend::reserve(&s.db, &crate::spend::Run::start("owner", limits), &req).unwrap()
}

#[tokio::test]
async fn a_model_that_is_answering_is_not_unloaded() {
    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    fake.lock().unwrap().loaded = vec!["tiny:1b".into()];
    let loads = Loads::new(engines.clone(), quick());
    let permit = reserve(&s, "tiny:1b");
    let (status, v) = ollama(&s, &loads, "unload", json!({"confirm_in_use": true})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("answering"), "{v}");
    let (_, v) = via(&s, &loads, "GET", "/model-picker/loads", json!({})).await;
    assert_eq!(v["ollama"]["loaded"][0]["in_use"], "yes", "{v}");
    assert_eq!(fake.lock().unwrap().generates().len(), 0);

    // A record older than this gateway run may be a leftover: the owner says.
    let later = Loads::new(engines.clone(), quick());
    let (status, v) = ollama(&s, &later, "unload", json!({})).await;
    assert_eq!((status, v["needs"].as_str()), (StatusCode::CONFLICT, Some("confirm_in_use")), "{v}");
    // One made since the gateway started is a reply that is being written,
    // however long ago that was: no confirmation unloads under it.
    let day = chrono::Duration::days(1);
    let asked = chrono::Utc::now() - day;
    s.db.with_conn(|c| Ok(c.execute("UPDATE spend_ledger SET created_at = ?1", [asked.to_rfc3339()])?)).unwrap();
    let running = Loads::new(engines.clone(), quick()).running_since(asked - day);
    let (status, v) = ollama(&s, &running, "unload", json!({"confirm_in_use": true})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("answering"), "{v}");
    let (_, v) = via(&s, &running, "GET", "/model-picker/loads", json!({})).await;
    assert_eq!(v["ollama"]["loaded"][0]["in_use"], "yes", "{v}");
    assert_eq!(fake.lock().unwrap().generates().len(), 0);

    // A reply that failed or was stopped releases the record.
    drop(permit);
    let (status, v) = ollama(&s, &loads, "unload", json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    settled(&s, &loads, "ollama").await;
    assert_eq!(fake.lock().unwrap().generates().len(), 1);
}

#[tokio::test]
async fn typing_loads_nothing_unless_the_owner_turned_it_on() {
    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    let loads = Loads::new(engines.clone(), LoadConfig { cooldown: PATIENT * 60, ..quick() });
    assert_eq!(loads.predict(&s, "owner".into(), "ollama", "tiny:1b").await, Err("Loading while you type is off."));
    assert_eq!(fake.lock().unwrap().requests.len(), 0);

    let (status, v) = via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": true})).await;
    assert_eq!((status, v["predictive"].as_bool()), (StatusCode::OK, Some(true)));
    assert_eq!(loads.predict(&s, "owner".into(), "llamacpp", "tiny:1b").await.is_err(), true);
    loads.predict(&s, "owner".into(), "ollama", "tiny:1b").await.unwrap();
    settled(&s, &loads, "ollama").await;
    // The cooldown holds back the next one.
    assert!(loads.predict(&s, "owner".into(), "ollama", "other:1b").await.is_err());
    assert_eq!(fake.lock().unwrap().generates().len(), 1);
}

#[tokio::test]
async fn at_most_one_predictive_load_at_a_time() {
    let (_d, s) = plain();
    let (engines, fake) = loader("silent").await;
    let loads = Loads::new(engines, quick());
    via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": true})).await;
    loads.predict(&s, "owner".into(), "ollama", "tiny:1b").await.unwrap();
    assert_eq!(loads.predict(&s, "owner".into(), "ollama", "other:1b").await, Err("Another load or unload is in progress."));
    via(&s, &loads, "POST", "/model-picker/cancel", json!({"engine": "ollama"})).await;
    settled(&s, &loads, "ollama").await;
    assert!(fake.lock().unwrap().generates().len() <= 1);
}

#[tokio::test]
async fn the_warm_pool_routes_load_nothing_for_others_or_when_off() {
    let (_d, s) = plain();
    let sid = session(&s, "local_only");
    let (_, agent) = principal::issue_agent(
        &s.db,
        &IssueAgent {
            agent_id: "a1".into(),
            session_id: sid,
            caps: vec![Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let app = crate::api::build_router(s.clone());
    let call = |token: String, uri: &'static str, body: serde_json::Value| {
        let app = app.clone();
        async move {
            let req = Request::builder()
                .method("POST")
                .uri(uri)
                .header("host", "127.0.0.1:7700")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json");
            let res = app.oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
            (status, serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default())
        }
    };
    let body = json!({"provider": "ollama", "model_id": "tiny:1b"});
    assert_eq!(call(agent, "/api/warm-pool/preload", body.clone()).await.0, StatusCode::FORBIDDEN);
    // Off by default: the owner's call loads nothing and claims nothing.
    let (status, v) = call(ROOT.into(), "/api/warm-pool/preload", body).await;
    assert_eq!((status, v["started"].as_bool()), (StatusCode::OK, Some(false)), "{v}");
    assert!(s.warm_pool.list().is_empty());
}

struct Llama {
    s: AppState,
    loads: Loads,
    host: crate::engine_host::Host,
    one: std::path::PathBuf,
    two: std::path::PathBuf,
    dir: crate::test_folders::Folder,
}

/// Two model files and a stand-in llama-server; `record_two` records the second.
fn llama(record_two: bool) -> Llama {
    let plain = crate::model_integrity::scanner::build_test_gguf(Some("{{ x }}"), &[]);
    llama_with(record_two, &plain, &plain)
}

/// `llama` with these two files.
fn llama_with(record_two: bool, first: &[u8], second: &[u8]) -> Llama {
    use crate::engine_host::{Host, HostConfig};
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let program = bin.join(fake_llama().file_name().unwrap());
    if std::fs::hard_link(fake_llama(), &program).is_err() {
        std::fs::copy(fake_llama(), &program).unwrap();
    }
    std::fs::write(bin.join("mode"), "ok").unwrap();
    let models = dir.path().join("models");
    std::fs::create_dir_all(&models).unwrap();
    let (one, two) = (models.join("one-q4.gguf"), models.join("two-q4.gguf"));
    std::fs::write(&one, first).unwrap();
    std::fs::write(&two, second).unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let s = state(&data, discovery(&[&one, &two], &[]));
    crate::model_integrity::observe(&s.db, &one).unwrap();
    if record_two {
        crate::model_integrity::observe(&s.db, &two).unwrap();
    }
    let host = Host::new(HostConfig {
        search_dirs: Some(vec![bin.clone()]),
        start_deadline: PATIENT,
        probe_timeout: PATIENT,
        system_config_dirs: Vec::new(),
        ..Default::default()
    });
    let loads = Loads::new(Engines { host: Some(host.clone()), ..closed() }, quick());
    Llama { dir, s, loads, host, one, two }
}

impl Llama {
    async fn ready(&self, name: &str) {
        let until = std::time::Instant::now() + PATIENT;
        loop {
            let v = settled(&self.s, &self.loads, "llamacpp").await;
            if v["llamacpp"]["server"]["state"] == "ready" && v["llamacpp"]["server"]["model"] == name {
                return;
            }
            assert!(std::time::Instant::now() < until, "{v}");
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Start the first file and wait until it serves.
    async fn serving_one(record_two: bool) -> Llama {
        let l = llama(record_two);
        let (status, v) = via(&l.s, &l.loads, "POST", "/model-picker/load", file(&l.one)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{v}");
        l.ready("one-q4.gguf").await;
        l
    }

    fn replace(&self) -> serde_json::Value {
        let mut body = file(&self.two);
        body["replace"] = json!(true);
        body
    }

    /// The first server still serves.
    fn still_one(&self) -> bool {
        crate::engine_host::running(Some(&self.host)).is_some_and(|r| r.model_id == "one-q4.gguf")
    }
}

fn file(p: &Path) -> serde_json::Value {
    json!({"provider": "llamacpp", "model_id": p.to_str().unwrap()})
}

#[tokio::test]
async fn a_reply_that_starts_during_the_checks_is_not_cut_off() {
    let l = Llama::serving_one(true).await;
    let (s, open) = (l.s.clone(), Arc::new(Mutex::new(None)));
    let kept = open.clone();
    *l.loads.before_stop.lock().unwrap() = Some(Box::new(move |_| {
        *kept.lock().unwrap() = Some(reserve_for(&s, "llamacpp", "one-q4.gguf"));
    }));
    assert_eq!(via(&l.s, &l.loads, "POST", "/model-picker/load", l.replace()).await.0, StatusCode::ACCEPTED);
    let v = settled(&l.s, &l.loads, "llamacpp").await;
    assert!(l.still_one(), "{v}");
    assert_eq!(v["llamacpp"]["last"]["result"], "not_loaded", "{v}");
    assert!(v["llamacpp"]["last"]["message"].as_str().unwrap().contains("answering"), "{v}");
    l.host.stop(&l.s.db, "owner").await;
}

#[tokio::test]
async fn cancelling_a_replacement_leaves_the_old_server_running() {
    let l = Llama::serving_one(true).await;
    *l.loads.before_stop.lock().unwrap() = Some(Box::new(|asked| asked.store(true, std::sync::atomic::Ordering::SeqCst)));
    assert_eq!(via(&l.s, &l.loads, "POST", "/model-picker/load", l.replace()).await.0, StatusCode::ACCEPTED);
    let v = settled(&l.s, &l.loads, "llamacpp").await;
    assert!(l.still_one(), "{v}");
    assert_eq!(v["llamacpp"]["last"]["result"], "cancelled", "{v}");
    assert!(v["llamacpp"]["last"]["message"].as_str().unwrap().contains("before anything was stopped"), "{v}");
    l.host.stop(&l.s.db, "owner").await;
}

#[tokio::test]
async fn a_replacement_that_cannot_start_stops_nothing() {
    // The second file is not recorded.
    let l = Llama::serving_one(false).await;
    let (status, v) = via(&l.s, &l.loads, "POST", "/model-picker/load", l.replace()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    let mut wrong = l.replace();
    crate::model_integrity::observe(&l.s.db, &l.two).unwrap();
    wrong["program"] = json!(l.dir.path().join("not-a-server").to_str().unwrap());
    let (status, v) = via(&l.s, &l.loads, "POST", "/model-picker/load", wrong).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    settled(&l.s, &l.loads, "llamacpp").await;
    assert!(l.still_one());
    l.host.stop(&l.s.db, "owner").await;
}

#[tokio::test]
async fn an_engines_error_text_is_not_recorded() {
    let (_d, s) = plain();
    let (engines, _fake) = loader("refusepath").await;
    let loads = Loads::new(engines, quick());
    assert_eq!(ollama(&s, &loads, "load", json!({})).await.0, StatusCode::ACCEPTED);
    let v = settled(&s, &loads, "ollama").await;
    assert!(v["ollama"]["last"]["message"].as_str().unwrap().contains("/home/someone"), "{v}");
    assert_eq!(load_rows(&s), ["tiny:1b"]);
}

#[tokio::test]
async fn typing_loads_only_into_an_empty_engine() {
    for (mode, resident, why) in [
        ("ok", vec!["tiny:1b"], "It is already loaded."),
        ("ok", vec!["other:1b"], "Another model is loaded."),
        ("nops", vec![], "TOOL could not tell what Ollama has loaded."),
    ] {
        let (_d, s) = plain();
        let (engines, fake) = loader(mode).await;
        fake.lock().unwrap().loaded = resident.iter().map(|m| m.to_string()).collect();
        let loads = Loads::new(engines, LoadConfig { cooldown: PATIENT * 60, ..quick() });
        via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": true})).await;
        assert_eq!(loads.predict(&s, "owner".into(), "ollama", "tiny:1b").await, Err(why));
        // One question to the engine, and the next pause asks nothing.
        for _ in 0..4 {
            assert!(loads.predict(&s, "owner".into(), "ollama", "tiny:1b").await.is_err());
        }
        assert_eq!(fake.lock().unwrap().requests.len(), 1);
        let (_, v) = via(&s, &loads, "GET", "/model-picker/loads", json!({})).await;
        assert!(v["ollama"]["busy"].is_null(), "{v}");
    }
}

#[tokio::test]
async fn while_typing_is_deciding_nothing_shows_and_the_owner_comes_first() {
    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    let held = Arc::new(tokio::sync::Notify::new());
    fake.lock().unwrap().hold_show = Some(held.clone());
    let loads = Loads::new(engines, quick());
    via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": true})).await;
    let (l, st) = (loads.clone(), s.clone());
    let typing = tokio::spawn(async move { l.predict(&st, "owner".into(), "ollama", "tiny:1b").await });
    let until = std::time::Instant::now() + PATIENT;
    while fake.lock().unwrap().shows == 0 {
        assert!(std::time::Instant::now() < until);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let (_, v) = via(&s, &loads, "GET", "/model-picker/loads", json!({})).await;
    assert!(v["ollama"]["busy"].is_null(), "{v}");
    let (status, v) = ollama(&s, &loads, "load", json!({"model_id": "other:1b"})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    settled(&s, &loads, "ollama").await;
    held.notify_one();
    assert_eq!(typing.await.unwrap(), Err("You loaded or unloaded something meanwhile."));
    assert_eq!(fake.lock().unwrap().generates().len(), 1);
}

#[tokio::test]
async fn the_picker_starts_and_stops_the_llama_server_through_the_engine_host() {
    let l = llama(true);
    let (s, loads, host, one, two) = (l.s.clone(), l.loads.clone(), l.host.clone(), l.one.clone(), l.two.clone());

    let (status, v) = via(&s, &loads, "POST", "/model-picker/load", file(&one)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    l.ready("one-q4.gguf").await;

    // Another model: the one that will stop is named, and nothing changes.
    let (status, v) = via(&s, &loads, "POST", "/model-picker/load", file(&two)).await;
    assert_eq!((status, v["needs"].as_str(), v["running"].as_str()), (StatusCode::CONFLICT, Some("replace"), Some("one-q4.gguf")), "{v}");
    let mut replace = file(&two);
    replace["replace"] = json!(true);
    // Not while it is answering.
    let permit = reserve_for(&s, "llamacpp", "one-q4.gguf");
    let (status, v) = via(&s, &loads, "POST", "/model-picker/load", replace.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    let stop = json!({"provider": "llamacpp", "model_id": "one-q4.gguf", "hosted": true});
    assert_eq!(via(&s, &loads, "POST", "/model-picker/unload", stop).await.0, StatusCode::CONFLICT);
    assert!(crate::engine_host::running(Some(&host)).is_some());
    drop(permit);
    let (status, v) = via(&s, &loads, "POST", "/model-picker/load", replace).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    l.ready("two-q4.gguf").await;

    let stop = json!({"provider": "llamacpp", "model_id": "two-q4.gguf", "hosted": true});
    let (status, v) = via(&s, &loads, "POST", "/model-picker/unload", stop).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    assert_eq!(host.status().await.state, crate::engine_host::Phase::Stopped);
    // The ids were given as paths; the rows name the files only.
    let models = load_rows(&s);
    assert!(models.iter().any(|m| m == "one-q4.gguf") && models.iter().any(|m| m == "two-q4.gguf"), "{models:?}");
    assert!(models.iter().all(|m| m == "one-q4.gguf" || m == "two-q4.gguf"), "{models:?}");
    let folder = l.dir.path().file_name().unwrap().to_str().unwrap();
    for r in serde_json::to_value(s.db.list_audit_log().unwrap()).unwrap().as_array().unwrap() {
        if r["tool_name"] == "model_load" {
            let text = format!("{} {}", r["command_or_args"], r["reason"]);
            assert!(!text.contains(folder), "{text}");
        }
    }
}

/// The model of each audit row this module wrote, after checking that no text
/// in the row holds a path.
fn load_rows(s: &AppState) -> Vec<String> {
    let rows = serde_json::to_value(s.db.list_audit_log().unwrap()).unwrap();
    rows.as_array()
        .unwrap()
        .iter()
        .filter(|r| r["tool_name"] == "model_load")
        .map(|r| {
            let what: serde_json::Value = serde_json::from_str(r["command_or_args"].as_str().unwrap()).unwrap();
            let fields = r.as_object().unwrap().iter().filter(|(k, _)| !matches!(k.as_str(), "command_or_args" | "sandbox_mode"));
            for text in fields.map(|f| f.1).chain(what.as_object().unwrap().values()).filter_map(|v| v.as_str()) {
                assert!(!text.contains('/') && !text.contains('\\'), "{r}");
            }
            what["model"].as_str().unwrap().to_string()
        })
        .collect()
}

#[test]
fn a_path_in_either_form_is_recorded_as_its_file_name() {
    let (_d, s) = plain();
    for id in [r"C:\Users\someone\models\m.gguf", "C:/Users/someone/models/m.gguf", "/home/someone/models/m.gguf", r"\\host\share\m.gguf"] {
        super::load::audit(&s.db, "owner", "start", "llamacpp", id, "ok", "");
    }
    assert_eq!(load_rows(&s), ["m.gguf"; 4]);
}

#[tokio::test]
async fn only_the_owners_call_loads_the_predicted_model() {
    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    let loads = Loads::new(engines, quick());
    via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": true})).await;
    let agent = agent(&s);
    for caller in [None, Some(agent)] {
        assert_eq!(loads.predict_for(&s, caller, "ollama", "tiny:1b").await, Err("Only the owner can load a model."));
    }
    assert_eq!(fake.lock().unwrap().requests.len(), 0);
    loads.predict_for(&s, Some(owner(&s)), "ollama", "tiny:1b").await.unwrap();
    settled(&s, &loads, "ollama").await;
    assert_eq!(fake.lock().unwrap().generates().len(), 1);
}

#[tokio::test]
async fn the_warm_pool_routes_check_the_owner_themselves() {
    let (_d, s) = plain();
    let app = crate::api::warm_pool_routes().layer(Extension(agent(&s))).with_state(s.clone());
    let call = |uri: &'static str, body: serde_json::Value| {
        let app = app.clone();
        async move {
            let req = Request::builder().method("POST").uri(uri).header("content-type", "application/json");
            let res = app.oneshot(req.body(Body::from(body.to_string())).unwrap()).await.unwrap();
            let status = res.status();
            let bytes = axum::body::to_bytes(res.into_body(), 1 << 20).await.unwrap();
            (status, serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or_default())
        }
    };
    let (status, v) = call("/warm-pool/preload", json!({"provider": "ollama", "model_id": "tiny:1b"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
}

fn agent(s: &AppState) -> Principal {
    let sid = session(s, "local_only");
    let (_, token) = principal::issue_agent(
        &s.db,
        &IssueAgent {
            agent_id: "a1".into(),
            session_id: sid,
            caps: vec![Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    principal::resolve(&s.db, ROOT, &token).unwrap()
}

// ---------- memory split, context size ----------

#[test]
fn the_parts_of_the_split_add_up_to_the_free_memory() {
    let mut h = hw(10.0, Some(8.0));
    h.kept_free_gb = Some(1.5);
    let sum = fit(&h, Some(4.0), Some(1.0), 0.5, 8192, false).sum.unwrap();
    assert_eq!((sum.free_gb, sum.kept_free_gb, sum.left_gb), (18.0, Some(1.5), Some(10.35)));
    let parts = sum.weights_gb.unwrap() + sum.context_gb.unwrap() + sum.extra_gb + 1.5 + 10.35;
    assert!((parts - sum.free_gb).abs() < 0.001, "{sum:?}");
    // Short of memory is shown as short, not as zero.
    assert_eq!(fit(&h, Some(20.0), Some(1.0), 0.0, 8192, false).sum.unwrap().left_gb, Some(-5.15));
    // Nothing is made up: a loaded model, a doubtful reading or a missing number.
    assert_eq!(fit(&h, Some(4.0), Some(1.0), 0.0, 8192, true).sum.unwrap().left_gb, None);
    assert_eq!(fit(&h, Some(4.0), None, 0.0, 8192, false).sum.unwrap().left_gb, None);
    h.gpu_reading_reliable = false;
    assert_eq!(fit(&h, Some(4.0), Some(1.0), 0.0, 8192, false).sum.unwrap().left_gb, None);
}

#[test]
fn a_shared_memory_pool_is_counted_once() {
    let with = |unified_memory: bool, cards: &[bool]| {
        let mut v = serde_json::to_value(report("test", &vec![(12.0, 6.0); cards.len()])).unwrap();
        for (card, unified) in v["gpus"]["value"].as_array_mut().unwrap().iter_mut().zip(cards) {
            card["unified"] = json!(unified);
        }
        v["memory"]["value"]["unified_memory"] = json!(unified_memory);
        v["memory"]["value"]["usable_for_models_gb"] = json!(6.5);
        gather::hardware(&serde_json::from_value(v).unwrap(), 16.0)
    };
    // The scan marks the memory or every graphics processor as shared.
    for h in [with(true, &[true]), with(true, &[false]), with(false, &[true])] {
        assert_eq!((h.unified, h.free_gpu_gb, h.cards, h.kept_free_gb), (true, None, 0, Some(1.5)), "{h:?}");
        let sum = fit(&h, Some(1.0), Some(1.0), 0.0, 8192, false).sum.unwrap();
        assert_eq!((sum.shared_pool, sum.free_gb), (true, h.free_ram_gb));
    }
    // A shared one beside a separate card leaves the card's own memory counted.
    let h = with(false, &[true, false]);
    assert_eq!((h.unified, h.free_gpu_gb, h.cards), (false, Some(6.0), 1));
}

/// 1 GB of context memory for every 8K tokens.
fn gigabyte_per_8k() -> Arch {
    Arch { layers: Some(32), kv_heads: Some(8), key_length: Some(128), ..Default::default() }
}

#[test]
fn the_suggested_context_is_the_largest_that_is_allowed_and_fits() {
    let suggest = |ram, limit| gather::suggest_context(&hw(ram, None), Some(2.0), &gigabyte_per_8k(), 0.0, limit, false);
    // 2 GB model, 0.65 GB engine memory: 8K needs 3.65, 16K 4.65, 32K 6.65, 64K 10.65.
    for (ram, want) in [
        (10.65, Some(65536)),
        (10.64, Some(32768)),
        (6.65, Some(32768)),
        (6.64, Some(16384)),
        (4.65, Some(16384)),
        (4.64, Some(8192)),
        (3.65, Some(8192)),
        (3.64, None),
    ] {
        assert_eq!(suggest(ram, Some(131072)).tokens, want, "{ram}");
    }
    assert_eq!(suggest(64.0, Some(32768)).tokens, Some(32768));
    assert_eq!(suggest(64.0, Some(32767)).tokens, Some(16384));
    assert!(suggest(64.0, Some(32768)).reason.starts_with("32K is the largest"));
    let not_known = |s: Suggestion| assert!(s.tokens.is_none() && s.reason.starts_with("Not known"), "{s:?}");
    not_known(suggest(3.0, Some(131072)));
    not_known(suggest(64.0, Some(4096)));
    not_known(suggest(64.0, None));
    let h = hw(64.0, None);
    not_known(gather::suggest_context(&h, None, &gigabyte_per_8k(), 0.0, Some(32768), false));
    not_known(gather::suggest_context(&h, Some(2.0), &Arch::default(), 0.0, Some(32768), false));
    not_known(gather::suggest_context(&h, Some(2.0), &gigabyte_per_8k(), 0.0, Some(32768), true));
}

#[tokio::test]
async fn a_smaller_loaded_context_than_the_chat_needs_is_said() {
    let mut e = local("m");
    e.loaded_ctx = Field::of(Source::Reported, Some(4096));
    let said = context_short(&e, 9000).unwrap();
    assert!(said.contains("4096") && said.contains("9000") && said.contains("does not change"), "{said}");
    assert_eq!(context_short(&e, 4096), None);
    e.loaded_ctx = Field::unknown();
    assert_eq!(context_short(&e, 9000), None);

    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    fake.lock().unwrap().loaded = vec!["tiny:1b".into()];
    fake.lock().unwrap().loaded_context = Some(4096);
    let (_, v) = call(&s, engines, owner(&s), "POST", "/model-picker", json!({"context_needed": 9000})).await;
    let of = |name: &str| v["entries"].as_array().unwrap().iter().find(|e| e["model_id"] == name).unwrap().clone();
    let said = of("tiny:1b")["context_short"].as_str().unwrap().to_string();
    assert!(said.starts_with("Ollama") && said.contains("4096") && said.contains("9000"), "{said}");
    assert!(of("other:1b")["context_short"].is_null());
}

// ---------- models changed to refuse less ----------

#[test]
fn the_class_is_recognised_by_whole_words_only() {
    for name in [
        "llama3.2-abliterated:3b",
        "someone/qwen3-abliterate",
        "Model-Abliteration-Q4.gguf",
        "mistral_uncensored_v2",
        "UNCENSORED2",
        "m-abliteratedv3",
        "decensored-7b",
        "gemma-refusal-removed",
        "gemma_refusals_removed",
        "x-norefusal",
        "x No Refusals",
        "QwenAbliterated",
        "Llama3Uncensored",
        "abliteratedQ4",
        "Qwen3-8B-abliterated-v2.1",
        "abliterated_i1-GGUF",
        "un-censored",
        "UnCensored-7b",
        "refusal-free",
        "DeCensored",
        "Llama-3-8B-DeCensored-GGUF",
    ] {
        assert!(gather::says_refusals_removed(name), "{name}");
    }
    for name in [
        "obliterated-7b",
        "unabliterated",
        "uncensorednet",
        "censored-model",
        "refusal-study",
        "removed-duplicates",
        "llama3.2:3b",
        "Mixtral-8x7B",
        "gemma-3n-E4B-it",
        "Llama-Guard-3",
        "refusal-classifier",
        "refusal-freeze",
        "",
    ] {
        assert!(!gather::says_refusals_removed(name), "{name}");
    }
}

/// A GGUF header of strings, one string list and 32-bit numbers.
fn header(strings: &[(&str, &str)], tags: &[&str], numbers: &[(&str, u32)]) -> Vec<u8> {
    let text = |b: &mut Vec<u8>, s: &str| {
        b.extend((s.len() as u64).to_le_bytes());
        b.extend(s.as_bytes());
    };
    let mut b = b"GGUF".to_vec();
    b.extend(3u32.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend(((strings.len() + numbers.len() + usize::from(!tags.is_empty())) as u64).to_le_bytes());
    for (key, value) in strings {
        text(&mut b, key);
        b.extend(8u32.to_le_bytes());
        text(&mut b, value);
    }
    if !tags.is_empty() {
        text(&mut b, "general.tags");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend((tags.len() as u64).to_le_bytes());
        tags.iter().for_each(|t| text(&mut b, t));
    }
    for (key, value) in numbers {
        text(&mut b, key);
        b.extend(4u32.to_le_bytes());
        b.extend(value.to_le_bytes());
    }
    b
}

#[test]
fn the_class_is_read_from_the_file_header() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let read = |strings: &[(&str, &str)], tags: &[&str]| {
        let path = dir.path().join("m.gguf");
        std::fs::write(&path, header(strings, tags, &[("llama.context_length", 4096)])).unwrap();
        let arch = gather::read_arch(&path).unwrap();
        assert_eq!(arch.ctx, Some(4096), "the rest of the header is still read");
        arch.refusals_removed
    };
    assert!(read(&[("general.name", "Qwen 3 Abliterated")], &[]));
    assert!(read(&[("general.finetune", "uncensored")], &[]));
    assert!(read(&[("general.basename", "x-decensored")], &[]));
    assert!(read(&[], &["chat", "abliterated"]));
    assert!(!read(&[("general.name", "Obliterated")], &["chat"]));
    assert!(!read(&[("general.description", "This model is not uncensored.")], &[]));
}

#[tokio::test]
async fn a_changed_model_is_only_used_when_the_owner_chooses_it() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let by_name = gguf(dir.path(), "m-abliterated-q4.gguf", "{{ x }}");
    let by_header = dir.path().join("plain-q4.gguf");
    std::fs::write(&by_header, header(&[("general.finetune", "uncensored")], &[], &[])).unwrap();
    // A folder's name is not the model's name.
    let folder = dir.path().join("uncensored");
    std::fs::create_dir(&folder).unwrap();
    let plain = gguf(&folder, "other-q4.gguf", "{{ x }}");
    let s = state(dir.path(), discovery(&[&by_name, &by_header, &plain], &[]));
    let (_, v) = call(&s, closed(), owner(&s), "POST", "/model-picker", json!({})).await;
    let class = |p: &Path| {
        v["entries"].as_array().unwrap().iter().find(|e| e["model_id"] == p.to_str().unwrap()).unwrap()["refusals_removed"].clone()
    };
    assert_eq!((class(&by_name), class(&by_header), class(&plain)), (json!("name"), json!("header"), json!(null)), "{v}");

    let mut changed = local("m-abliterated");
    changed.refusals_removed = Some("name");
    let mut weak = local("weak");
    weak.fit.badge = Badge::Unknown;
    weak.tok_per_sec = Field::of(Source::Measured, Some(1.0));
    let c = pick(&[changed.clone(), weak], "api_ok", false, None, Some(&key(&changed)));
    assert_eq!(c.pick.as_ref().unwrap().model_id, "weak");
    assert!(c.runners_up.iter().any(|r| r.why_not == NOT_ON_ITS_OWN), "{c:?}");
    // Not even as the current model, when nothing else is left.
    let c = pick(&[changed.clone()], "api_ok", false, None, Some(&key(&changed)));
    assert_eq!((c.status, c.pick), ("none", None));
    // By hand it works like any other model.
    let c = pick(&[changed.clone()], "api_ok", false, Some(&key(&changed)), None);
    assert_eq!(c.status, "pinned");
    assert!(changed.file_check.is_none() && !changed.blocked());
}

#[tokio::test]
async fn a_changed_model_is_not_loaded_while_typing_but_loads_when_asked() {
    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    fake.lock().unwrap().finetune = Some("abliterated");
    let loads = Loads::new(engines.clone(), quick());
    via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": true})).await;
    let refused = loads.predict(&s, "owner".into(), "ollama", "tiny:1b").await.unwrap_err();
    assert!(refused.contains("only loaded when you ask"), "{refused}");
    assert_eq!(fake.lock().unwrap().generates().len(), 0);
    let used = json!({"provider": "ollama", "model_id": "tiny:1b"});
    let (status, v) = call(&s, engines, owner(&s), "POST", "/model-picker/use", used).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = ollama(&s, &loads, "load", json!({})).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    settled(&s, &loads, "ollama").await;
    assert_eq!(fake.lock().unwrap().generates().len(), 1);
}

// ---------- leftovers ----------

#[tokio::test]
async fn turning_typing_loads_off_while_tool_looks_sends_nothing() {
    let (_d, s) = plain();
    let (engines, fake) = loader("ok").await;
    let held = Arc::new(tokio::sync::Notify::new());
    fake.lock().unwrap().hold_show = Some(held.clone());
    let loads = Loads::new(engines, quick());
    via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": true})).await;
    let (l, st) = (loads.clone(), s.clone());
    let typing = tokio::spawn(async move { l.predict(&st, "owner".into(), "ollama", "tiny:1b").await });
    let until = std::time::Instant::now() + PATIENT;
    while fake.lock().unwrap().shows == 0 {
        assert!(std::time::Instant::now() < until);
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    via(&s, &loads, "PUT", "/model-picker/predictive", json!({"on": false})).await;
    held.notify_one();
    assert_eq!(typing.await.unwrap(), Err("Loading while you type is off."));
    settled(&s, &loads, "ollama").await;
    assert_eq!(fake.lock().unwrap().generates().len(), 0);
}

#[test]
fn a_waiting_caller_reads_when_the_first_one_ran_out_of_time() {
    use std::time::Duration;
    let runtime = tokio::runtime::Builder::new_current_thread().max_blocking_threads(1).enable_all().build().unwrap();
    runtime.block_on(async {
        // The only thread for reads is taken, so the first read cannot start in time.
        let (release, held) = std::sync::mpsc::channel::<()>();
        let busy = tokio::task::spawn_blocking(move || held.recv());
        let reads = Arc::new(gather::Reads::new(8));
        let call = |deadline: Duration| {
            let reads = reads.clone();
            tokio::spawn(async move { gather::look_at(&reads, [("p".to_string(), false)].into(), deadline, |_, _| 1).await })
        };
        let first = call(Duration::from_millis(50));
        let second = call(PATIENT);
        assert!(first.await.unwrap().is_empty());
        release.send(()).unwrap();
        busy.await.unwrap().unwrap();
        assert_eq!(second.await.unwrap().get("p"), Some(&1));
    });
}

#[tokio::test]
async fn the_starting_message_goes_when_the_server_is_ready_or_stopped() {
    let l = Llama::serving_one(true).await;
    let (_, v) = via(&l.s, &l.loads, "GET", "/model-picker/loads", json!({})).await;
    assert!(v["llamacpp"]["last"].is_null(), "{v}");
    l.host.stop(&l.s.db, "owner").await;
    let (_, v) = via(&l.s, &l.loads, "GET", "/model-picker/loads", json!({})).await;
    assert!(v["llamacpp"]["last"].is_null(), "{v}");
}

#[tokio::test]
async fn the_server_starts_with_the_suggested_or_the_chosen_context() {
    let shape = |layers: u32, heads: u32, dim: u32| {
        let numbers = [
            ("llama.block_count", layers),
            ("llama.attention.head_count", heads),
            ("llama.attention.key_length", dim),
            ("llama.context_length", 32768),
        ];
        header(&[], &[], &numbers)
    };
    // The first needs almost nothing for its context, the second 1 GB for
    // every 8K tokens.
    let mut l = llama_with(true, &shape(1, 1, 8), &shape(32, 8, 128));
    // 8 GB free, whatever this computer has.
    l.loads = Loads::new(Engines { free_ram_gb: || 8.0, ..l.loads.engines.clone() }, quick());
    let host = l.host.clone();
    let context = || async { host.status().await.run.and_then(|r| r.settings.context) };

    let (status, v) = via(&l.s, &l.loads, "POST", "/model-picker/load", file(&l.one)).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    l.ready("one-q4.gguf").await;
    assert_eq!(context().await, Some(32768), "the suggested size: the model's own limit");

    let mut body = l.replace();
    body["context"] = json!(100);
    assert_eq!(via(&l.s, &l.loads, "POST", "/model-picker/load", body.clone()).await.0, StatusCode::BAD_REQUEST);
    // 128 GB of context memory: asked a second time, and nothing is stopped.
    body["context"] = json!(1_048_576);
    let (status, v) = via(&l.s, &l.loads, "POST", "/model-picker/load", body.clone()).await;
    assert_eq!((status, v["needs"].as_str()), (StatusCode::CONFLICT, Some("confirm_too_large")), "{v}");
    assert_eq!(context().await, Some(32768));
    body["confirm_too_large"] = json!(true);
    let (status, v) = via(&l.s, &l.loads, "POST", "/model-picker/load", body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    l.ready("two-q4.gguf").await;
    assert_eq!(context().await, Some(1_048_576), "the owner's choice");
    l.host.stop(&l.s.db, "owner").await;
}

// ---------- the model a new chat starts with ----------

#[tokio::test]
async fn a_new_chat_never_starts_with_a_changed_model() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let by_name = gguf(dir.path(), "a-abliterated.gguf", "{{ x }}");
    let by_header = dir.path().join("b-plain.gguf");
    std::fs::write(&by_header, header(&[("general.finetune", "uncensored")], &[], &[])).unwrap();
    let plain = gguf(dir.path(), "c-plain.gguf", "{{ x }}");
    let ask = |files: Vec<std::path::PathBuf>, engines: Engines| async move {
        let data = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let files: Vec<&Path> = files.iter().map(|p| p.as_path()).collect();
        // A cloud key is configured: it changes nothing here.
        let s = state(data.path(), discovery(&files, &["gemini"]));
        call(&s, engines, owner(&s), "GET", "/model-picker/starting-model", json!({})).await
    };
    let (status, v) = ask(vec![by_name.clone(), by_header.clone(), plain.clone()], closed()).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["model"]["model_id"], plain.to_str().unwrap(), "{v}");
    // The order is the scan's.
    let (_, v) = ask(vec![plain.clone(), by_name.clone()], closed()).await;
    assert_eq!(v["model"]["model_id"], plain.to_str().unwrap(), "{v}");
    // Only changed models: said so, and nothing is put in their place.
    let (_, v) = ask(vec![by_name, by_header], closed()).await;
    assert_eq!(v, json!({"local_models": true, "model": null, "changed_only": true}));
    let (_, v) = ask(vec![], closed()).await;
    assert_eq!(v, json!({"local_models": false, "model": null, "changed_only": false}));
    // No time to read the header: an error, not the unchecked first entry.
    let (status, v) = ask(vec![plain], Engines { file_deadline: std::time::Duration::ZERO, ..closed() }).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    assert!(v["model"].is_null(), "{v}");
}

#[tokio::test]
async fn ollamas_header_counts_for_the_starting_model_too() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let mut found = discovery(&[], &[]);
    found["local_models"] = json!([{"id": "t", "name": "tiny:1b", "source_runtime": "ollama", "format": "GGUF", "quant": "",
        "size_gb": 1.0, "est_params_b": 1.0, "path_or_ref": "tiny:1b", "license_hint": "", "endpoint": "http://127.0.0.1:11434/v1"}]);
    let s = state(dir.path(), found);
    let (engines, fake) = loader("ok").await;
    let get = |engines: Engines| call(&s, engines, owner(&s), "GET", "/model-picker/starting-model", json!({}));
    let (_, v) = get(engines.clone()).await;
    assert_eq!(v["model"], json!({"source_runtime": "ollama", "model_id": "tiny:1b"}), "{v}");
    fake.lock().unwrap().finetune = Some("abliterated");
    let (_, v) = get(engines.clone()).await;
    assert_eq!(v, json!({"local_models": true, "model": null, "changed_only": true}));
    assert!(fake.lock().unwrap().generates().is_empty(), "nothing is loaded");
    let (status, v) = get(closed()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{v}");
}

#[tokio::test]
async fn a_file_that_was_not_read_through_is_not_the_starting_model() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    // A value of an unknown type ends the reading before the name.
    let mut half = header(&[], &[], &[]);
    half[16..24].copy_from_slice(&2u64.to_le_bytes());
    for (key, kind, value) in [("a.b", 99u32, &b""[..]), ("general.finetune", 8, b"uncensored")] {
        half.extend((key.len() as u64).to_le_bytes());
        half.extend(key.as_bytes());
        half.extend(kind.to_le_bytes());
        if kind == 8 {
            half.extend((value.len() as u64).to_le_bytes());
        }
        half.extend(value);
    }
    for (name, bytes) in [("half.gguf", half), ("other.gguf", b"XXXX".to_vec())] {
        let file = dir.path().join(name);
        std::fs::write(&file, bytes).unwrap();
        let data = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let s = state(data.path(), discovery(&[&file], &[]));
        let (status, v) = call(&s, closed(), owner(&s), "GET", "/model-picker/starting-model", json!({})).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{name}: {v}");
        assert!(v["model"].is_null(), "{v}");
    }
}

#[tokio::test]
async fn a_model_ollama_runs_elsewhere_is_not_the_starting_model() {
    let found = |name: &str| {
        let mut found = discovery(&[], &[]);
        found["local_models"] = json!([{"id": name, "name": name, "source_runtime": "ollama", "format": "GGUF", "quant": "",
            "size_gb": 1.0, "est_params_b": 1.0, "path_or_ref": name, "license_hint": "", "endpoint": "http://127.0.0.1:11434/v1"}]);
        found
    };
    let elsewhere = json!({"local_models": true, "model": null, "changed_only": false});
    for (name, show, status) in [
        ("big:120b-cloud", json!({"model_info": {}}), StatusCode::OK),
        ("copy:1b", json!({"remote_host": "https://example.com", "remote_model": "x"}), StatusCode::OK),
        ("odd:1b", json!([]), StatusCode::SERVICE_UNAVAILABLE),
        ("empty:1b", json!({}), StatusCode::SERVICE_UNAVAILABLE),
    ] {
        let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let s = state(dir.path(), found(name));
        let engines = fake_ollama_with(json!({"models": []}), Some(show)).await;
        let (got, v) = call(&s, engines, owner(&s), "GET", "/model-picker/starting-model", json!({})).await;
        assert_eq!(got, status, "{name}: {v}");
        if status == StatusCode::OK {
            assert_eq!(v, elsewhere, "{name}");
        } else {
            assert!(v["model"].is_null(), "{name}: {v}");
        }
    }
}

#[test]
fn a_long_list_of_tags_or_a_long_name_is_read_within_bounds() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let read = |mut bytes: Vec<u8>, extra: &[u8]| {
        bytes.extend(extra);
        let path = dir.path().join("h.gguf");
        std::fs::write(&path, bytes).unwrap();
        gather::read_arch(&path).unwrap()
    };
    // A list of bytes under the tags key is stepped over in one go: the key
    // after it is still read.
    let mut bytes = header(&[], &[], &[]);
    bytes[16..24].copy_from_slice(&2u64.to_le_bytes());
    let mut list = (12u64).to_le_bytes().to_vec();
    list.extend(b"general.tags");
    list.extend(9u32.to_le_bytes());
    list.extend(0u32.to_le_bytes());
    list.extend((8u64 << 20).to_le_bytes());
    list.extend(vec![0u8; 8 << 20]);
    let after = header(&[], &[], &[("llama.context_length", 4096)]);
    list.extend(&after[24..]);
    assert_eq!(read(bytes, &list).ctx, Some(4096));

    // The start of a long name counts, and what follows it is still read.
    let long = format!("abliterated {}", "a".repeat(600));
    let arch = read(header(&[("general.name", &long)], &[], &[("llama.context_length", 4096)]), &[]);
    assert_eq!((arch.refusals_removed, arch.ctx), (true, Some(4096)));
}

#[test]
fn a_size_that_would_also_be_short_of_memory_is_not_suggested() {
    let mut h = hw(10.65, None);
    h.kept_free_gb = Some(1.5);
    let suggested = gather::suggest_context(&h, Some(2.0), &gigabyte_per_8k(), 0.0, Some(131072), false);
    assert_eq!(suggested.tokens, Some(32768));
    let left = fit(&h, Some(2.0), gigabyte_per_8k().context_gb(32768, "f16"), 0.0, 32768, false).sum.unwrap().left_gb;
    assert!(left.unwrap() >= 0.0, "{left:?}");
}

#[tokio::test]
async fn the_context_of_tools_server_is_what_it_reports_not_what_was_asked() {
    let numbers =
        [("llama.block_count", 1), ("llama.attention.head_count", 1), ("llama.attention.key_length", 8), ("llama.context_length", 32768)];
    let shape = header(&[], &[], &numbers);
    let l = llama_with(true, &shape, &shape);
    let mut body = file(&l.one);
    body["context"] = json!(131072);
    let (status, v) = via(&l.s, &l.loads, "POST", "/model-picker/load", body).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{v}");
    l.ready("one-q4.gguf").await;
    let engines = Engines { host: Some(l.host.clone()), ..closed() };
    let (_, v) = call(&l.s, engines, owner(&l.s), "POST", "/model-picker", json!({"context_needed": 60000})).await;
    let e = v["entries"].as_array().unwrap().iter().find(|e| e["hosted"] == true).unwrap();
    // The stand-in server reports 4096.
    assert_eq!(e["loaded_ctx"], json!({"value": 4096, "source": "reported"}), "{v}");
    assert!(e["context_short"].as_str().unwrap().contains("4096"), "{v}");
    // No time to answer: the list still comes, and the size is unknown.
    let engines = Engines { host: Some(l.host.clone()), probe_timeout: std::time::Duration::ZERO, ..closed() };
    let (_, v) = call(&l.s, engines, owner(&l.s), "POST", "/model-picker", json!({})).await;
    let e = v["entries"].as_array().unwrap().iter().find(|e| e["hosted"] == true).unwrap();
    assert_eq!(e["loaded_ctx"]["value"], serde_json::Value::Null, "{v}");
    l.host.stop(&l.s.db, "owner").await;
}

// ---------- speed from past replies ----------

#[test]
fn the_reason_names_where_the_speed_came_from() {
    for (source, word) in [(Source::Reported, "reported"), (Source::Estimated, "estimated")] {
        let mut e = local("a");
        e.tok_per_sec = Field::of(source, Some(20.0));
        let c = pick(&[e], "api_ok", false, None, None);
        let said = format!("About 20 tokens per second here ({word}).");
        assert!(c.reasons.contains(&said), "{:?}", c.reasons);
    }
}

/// One past reply of the stand-in engine's model, saved as the chat saves it.
fn past_reply(s: &AppState, tok_per_sec: f64, source: &str) {
    let m = crate::providers::GenerationMetrics { tok_per_sec, tok_per_sec_source: source.into(), ..Default::default() };
    s.db.record_usage(&crate::db::UsageRecord {
        id: uuid::Uuid::new_v4().to_string(),
        session_id: "s".into(),
        provider: "ollama".into(),
        model_id: "tiny:1b".into(),
        residency: "Local".into(),
        input_tokens: 1,
        output_tokens: 1,
        cached_tokens: 0,
        ttft_ms: 0.0,
        cold_load_ms: 0.0,
        tok_per_sec: m.tok_per_sec,
        cache_hit_rate: 0.0,
        context_used: 0,
        context_limit: 8192,
        est_cost_usd: 0.0,
        cost_source: "estimated".into(),
        created_at: chrono::Utc::now().to_rfc3339(),
        cache: crate::db::UsageCacheFields::from_metrics(&m),
    })
    .unwrap();
}

async fn listed_speed(s: &AppState) -> (Option<f64>, Source) {
    let got = gather::gather(s, &fake_ollama().await, 8192).await;
    let m = got.entries.iter().find(|e| e.model_id == "tiny:1b").unwrap();
    (m.tok_per_sec.value, m.tok_per_sec.source)
}

#[tokio::test]
async fn speed_is_reported_when_every_reply_in_it_had_a_reported_count() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    for speed in [10.0, 30.0, 20.0] {
        past_reply(&s, speed, "whole_reply");
    }
    // A reply with no speed is not part of the median.
    past_reply(&s, 0.0, "estimated");
    assert_eq!(listed_speed(&s).await, (Some(20.0), Source::Reported));
}

#[tokio::test]
async fn rows_without_a_speed_do_not_push_replies_out() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    past_reply(&s, 20.0, "whole_reply");
    // As many newer rows as are read, none with a speed: what embeddings leave.
    for _ in 0..200 {
        past_reply(&s, 0.0, "");
    }
    assert_eq!(listed_speed(&s).await, (Some(20.0), Source::Reported));
    // Every other reader still gets the newest rows of every kind.
    assert!(s.db.list_usage(None).unwrap().iter().all(|u| u.tok_per_sec == 0.0));
}

#[tokio::test]
async fn speed_over_mixed_replies_is_estimated() {
    for other in ["estimated", ""] {
        let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let s = state(dir.path(), discovery(&[], &[]));
        past_reply(&s, 10.0, "whole_reply");
        past_reply(&s, 30.0, other);
        past_reply(&s, 20.0, "whole_reply");
        assert_eq!(listed_speed(&s).await, (Some(20.0), Source::Estimated), "{other:?}");
    }
}

#[tokio::test]
async fn speed_from_an_older_database_is_estimated() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let s = state(dir.path(), discovery(&[], &[]));
    past_reply(&s, 10.0, "whole_reply");
    drop(s);
    rusqlite::Connection::open(dir.path().join("test.db"))
        .unwrap()
        .execute_batch("ALTER TABLE usage_ledger DROP COLUMN tok_per_sec_source;")
        .unwrap();

    let s = state(dir.path(), discovery(&[], &[]));
    assert_eq!(s.db.list_usage(None).unwrap()[0].cache.tok_per_sec_source, None);
    assert_eq!(listed_speed(&s).await, (Some(10.0), Source::Estimated));
}
