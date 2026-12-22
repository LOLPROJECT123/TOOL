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
    Hardware { free_ram_gb: ram, free_gpu_gb: gpu, gpu_reading_reliable: true, cards: gpu.is_some() as usize }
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let h = gather::hardware(&report("windows-cim", &[(4.0, 4.0)]));
    assert!(!h.gpu_reading_reliable);
    let mut shaky = hw(2.0, Some(4.0));
    shaky.gpu_reading_reliable = false;
    assert_eq!(fit(&shaky, Some(40.0), Some(1.0), 0.0, 8192, false).badge, Badge::Unknown);
    assert_eq!(fit(&shaky, Some(40.0), None, 0.0, 8192, false).badge, Badge::Unknown);

    // Unreadable is not 0 GB.
    let h = gather::hardware(&report("amd-sysfs", &[(0.0, 0.0)]));
    assert_eq!((h.free_gpu_gb, h.gpu_reading_reliable), (None, false));

    // Two cards: the freer one, not the sum, and it is said.
    let h = gather::hardware(&report("nvidia-smi", &[(8.0, 6.0), (8.0, 7.0)]));
    assert_eq!((h.free_gpu_gb, h.cards), (Some(7.0), 2));
    let f = fit(&hw(16.0, Some(7.0)), Some(4.0), Some(1.0), 0.0, 8192, false);
    assert!(!f.reason.contains("graphics cards"));
    let two = Hardware { cards: 2, ..hw(16.0, Some(7.0)) };
    assert!(fit(&two, Some(4.0), Some(1.0), 0.0, 8192, false).reason.contains("2 graphics cards"));
}

// ---------- context, reasons, pins ----------

#[tokio::test]
async fn context_is_excluded_on_the_real_need_only() {
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
    let dir = tempfile::tempdir().unwrap();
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
