//! Against a stand-in program only, never a real engine.

use super::report::{Figures, Row};
use super::*;
use crate::db::Database;
use crate::engine_host::{model_id_of, HostConfig, Phase};
use crate::model_integrity::{self, scanner::build_test_gguf};
use axum::body::Body;
use axum::http::Request;
use axum::Router;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;
use tower::ServiceExt;

const ROOT: &str = "root-token-for-measure-tests";
const PROGRAM: &str = if cfg!(windows) { "llama-server.exe" } else { "llama-server" };

/// The fake server, compiled once per test run.
fn fake() -> &'static Path {
    static BIN: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &BIN.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("fake_llama_server.rs");
        std::fs::write(&source, include_str!("testdata/fake_llama_server.rs")).unwrap();
        let out = dir.path().join(PROGRAM);
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
        let status = std::process::Command::new(rustc)
            .args(["--edition", "2021", "-o"])
            .arg(&out)
            .arg(&source)
            .status()
            .expect("rustc runs");
        assert!(status.success(), "the fake server must build");
        (dir, out)
    })
    .1
}

fn install(folder: &Path) {
    std::fs::create_dir_all(folder).unwrap();
    let to = folder.join(PROGRAM);
    // A link, not a copy: a freshly written program can be "busy" on Linux.
    if std::fs::hard_link(fake(), &to).is_err() {
        std::fs::copy(fake(), &to).unwrap();
    }
}

fn app_state(data: &Path) -> AppState {
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = data.to_path_buf();
    cfg.db_path = data.join("harness.db");
    cfg.auth_token = ROOT.into();
    AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: crate::providers::SecretVault::with_backend(Arc::new(
            crate::providers::keychain::MemoryFallbackKeychain::default(),
        )),
        warm_pool: crate::runtime::WarmPool::new(1),
        discovery: Arc::new(RwLock::new(None)),
        pricing: crate::pricing::PricingRegistry::new_with_defaults(),
        fleet: crate::fleet::FleetState::default(),
        agents: crate::agents::AgentState::default(),
        messaging: crate::messaging::MessagingState::default(),
        blackboard: crate::blackboard::BlackboardState::default(),
        offline: crate::offline::OfflineState::default(),
        engine: crate::harness_engine::EngineRuntimeState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
        ecosystem: crate::local_engines::EcosystemState::default(),
    }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<String>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v)).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

struct T {
    bin: PathBuf,
    model: PathBuf,
    state: AppState,
    host: Host,
    app: Router,
    dir: crate::test_folders::Folder,
}

/// A running, ready server with `change` applied to a plain start.
async fn setup_with(change: impl FnOnce(&mut StartRequest)) -> T {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let state = app_state(&data);
    let models = dir.path().join("models");
    std::fs::create_dir_all(&models).unwrap();
    let model = models.join("tiny-q4.gguf");
    std::fs::write(&model, build_test_gguf(Some("{{ messages }}"), &[])).unwrap();
    model_integrity::observe(&state.db, &model).unwrap();
    let bin = dir.path().join("bin");
    install(&bin);
    let host = Host::new(HostConfig {
        search_dirs: Some(vec![bin.clone(), dir.path().join("bin2")]),
        start_deadline: Duration::from_secs(60),
        probe_timeout: Duration::from_secs(20),
        end_limit: Duration::from_secs(10),
        system_config_dirs: Vec::new(),
    });
    let app = app_for(&state, Measurer::new(host.clone()));
    let t = T { dir, bin, model, state, host, app };
    let mut req = t.request();
    change(&mut req);
    t.start(req).await;
    t
}

async fn setup() -> T {
    setup_with(|_| {}).await
}

fn app_for(state: &AppState, measurer: Measurer) -> Router {
    let owner = crate::principal::resolve(&state.db, ROOT, ROOT).unwrap();
    routes_with(measurer).layer(Extension(owner)).with_state(state.clone())
}

impl T {
    fn request(&self) -> StartRequest {
        StartRequest {
            program: self.bin.join(PROGRAM).to_string_lossy().into_owned(),
            model_id: model_id_of(&self.model.to_string_lossy()),
            ..Default::default()
        }
    }

    async fn start(&self, req: StartRequest) {
        self.host
            .start(self.state.db.clone(), self.state.config.data_dir.clone(), "owner".into(), req)
            .await
            .expect("start");
        self.ready().await;
    }

    async fn restart_as(&self, req: StartRequest) {
        self.host.stop(&self.state.db, "owner").await;
        self.start(req).await;
    }

    async fn ready(&self) {
        for _ in 0..600 {
            if self.host.status().await.state == Phase::Ready {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never ready");
    }

    fn file(&self, name: &str, text: &str) {
        std::fs::write(self.bin.join(name), text).unwrap();
    }

    /// The argument line of every server started.
    fn starts(&self) -> Vec<String> {
        std::fs::read_to_string(self.bin.join("starts")).unwrap_or_default().lines().map(String::from).collect()
    }

    fn sha(&self) -> String {
        let files = self.state.db.list_model_files().unwrap();
        files.iter().find(|f| f.file_name == "tiny-q4.gguf").unwrap().sha256.clone()
    }

    async fn get(&self) -> Value {
        let (code, view) = call(&self.app, "GET", "/engine-measure", ROOT, None).await;
        assert_eq!(code, StatusCode::OK, "{view}");
        view
    }

    async fn post(&self, body: Value) -> (StatusCode, Value) {
        call(&self.app, "POST", "/engine-measure", ROOT, Some(body.to_string())).await
    }

    async fn begin(&self, change: Option<Value>) {
        let mut body = json!({ "sha256": self.sha() });
        if let Some(change) = change {
            body["change"] = change;
            body["confirm_restart"] = json!(true);
        }
        let (code, reply) = self.post(body).await;
        assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
    }

    /// Wait until no measurement runs; the newest result.
    async fn finished(&self) -> Value {
        for _ in 0..1200 {
            let view = self.get().await;
            if view["running"].is_null() {
                return view["results"][0].clone();
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never finished: {}", self.get().await);
    }

    async fn finished_stored(&self) -> Value {
        // Asking the routes would ask the stand-in how busy it is, so wait on
        // the stored row while a test holds it busy.
        for _ in 0..1200 {
            let running: i64 = self
                .state
                .db
                .with_conn(|c| {
                    let sql = "SELECT COUNT(*) FROM engine_measurements WHERE state = 'running'";
                    Ok(c.query_row(sql, [], |r| r.get(0))?)
                })
                .unwrap();
            if running == 0 {
                return self.finished().await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("never stored");
    }

    async fn until_step(&self, words: &str) {
        for _ in 0..1200 {
            let view = self.get().await;
            if view["running"]["step"].as_str().is_some_and(|s| s.contains(words)) {
                return;
            }
            assert!(!view["running"].is_null(), "ended before \"{words}\": {view}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("never reached \"{words}\"");
    }

    async fn cancel(&self) {
        let (code, _) = call(&self.app, "POST", "/engine-measure/cancel", ROOT, None).await;
        assert_eq!(code, StatusCode::OK);
    }

    /// Wait until `n` servers have said they started.
    async fn until_starts(&self, n: usize) {
        for _ in 0..600 {
            if self.starts().len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("only {:?}", self.starts());
    }

    /// The chat requests the stand-ins got, one line each.
    fn chats_text(&self) -> String {
        std::fs::read_to_string(self.bin.join("chats")).unwrap_or_default()
    }

    /// Every chat request the stand-ins got: system message and user message.
    fn chats(&self) -> Vec<(String, String)> {
        let text = std::fs::read_to_string(self.bin.join("chats")).unwrap_or_default();
        text.lines()
            .map(|line| {
                let v: Value = serde_json::from_str(line).unwrap();
                let content = |i: usize| v["messages"][i]["content"].as_str().unwrap().to_string();
                (content(0), content(1))
            })
            .collect()
    }

    /// The server runs with the plain choices of the first start.
    async fn assert_old_settings_run(&self) {
        let status = self.host.status().await;
        assert_eq!(status.state, Phase::Ready, "{status:?}");
        let settings = status.run.unwrap().settings;
        assert_eq!((settings.parallel, settings.gpu_layers), (None, None));
    }
}

fn row<'a>(result: &'a Value, side: usize, key: &str) -> &'a Value {
    result["sides"][side]["figures"]["rows"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["key"] == key))
        .unwrap_or_else(|| panic!("no row {key}: {result}"))
}

fn spread(result: &Value, side: usize, key: &str) -> (f64, f64, f64, u64) {
    let r = row(result, side, key);
    let n = |name: &str| r[name].as_f64().unwrap_or_else(|| panic!("{name} of {key} is unknown: {r}"));
    (n("median"), n("min"), n("max"), r["runs"].as_u64().unwrap())
}

fn verdict(result: &Value, key: &str) -> String {
    result["verdicts"]
        .as_array()
        .and_then(|all| all.iter().find(|v| v["key"] == key))
        .and_then(|v| v["text"].as_str())
        .unwrap_or_else(|| panic!("no verdict {key}: {result}"))
        .to_string()
}

// --- Measuring ---

#[tokio::test]
async fn median_and_range_come_from_the_three_rounds_without_the_warm_up() {
    let t = setup().await;
    t.begin(None).await;
    let result = t.finished().await;
    assert_eq!(result["state"], "done", "{result}");
    // The warm-up said 900; the rounds said 100, 104 and 102.
    assert_eq!(spread(&result, 0, "short_write"), (102.0, 100.0, 104.0, 3));
    assert_eq!(spread(&result, 0, "long_write"), (102.0, 100.0, 104.0, 3));
    assert_eq!(spread(&result, 0, "long_read"), (1002.0, 1000.0, 1004.0, 3));
    assert_eq!(spread(&result, 0, "again_cached"), (989.0, 988.0, 990.0, 3));
    assert!(spread(&result, 0, "long_total").0 >= 0.0);
    let figures = &result["sides"][0]["figures"];
    assert_eq!(figures["long_tokens"], 1000);
    assert_eq!(figures["long_tokens_estimated"], false);
    assert_eq!(figures["disturbed"], false);
    assert_eq!(figures["could_tell"], true);
    assert_eq!(result["sides"][0]["current"], true);
    assert_eq!(t.starts().len(), 1, "measuring does not restart");
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_figure_the_engine_does_not_report_is_unknown() {
    let t = setup().await;
    t.file("no-timings", "");
    t.begin(None).await;
    let result = t.finished().await;
    for key in ["short_write", "long_read", "long_write", "again_cached", "again_write"] {
        let r = row(&result, 0, key);
        assert!(r["median"].is_null() && r["min"].is_null() && r["runs"] == 0, "{r}");
    }
    assert_eq!(spread(&result, 0, "long_total").3, 3);
    assert_eq!(result["sides"][0]["figures"]["long_tokens_estimated"], true);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_context_too_small_for_the_long_prompt_is_said() {
    let t = setup_with(|r| r.context = Some(512)).await;
    t.begin(None).await;
    let result = t.finished().await;
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(spread(&result, 0, "short_write").3, 3);
    assert_eq!(row(&result, 0, "long_write")["runs"], 0);
    let why = result["sides"][0]["figures"]["long_skipped"].as_str().unwrap();
    assert!(why.contains("context is too small"), "{why}");

    // A shorter long prompt where only that fits.
    let mut req = t.request();
    req.context = Some(1024);
    t.restart_as(req).await;
    t.begin(None).await;
    let result = t.finished().await;
    assert_eq!(result["sides"][0]["figures"]["shortened"], true, "{result}");
    assert_eq!(result["sides"][0]["figures"]["long_chars"], 2304);

    // No room at all: no figures.
    let mut req = t.request();
    req.context = Some(256);
    req.parallel = Some(2);
    t.restart_as(req).await;
    t.begin(None).await;
    let result = t.finished().await;
    assert_eq!(result["state"], "failed", "{result}");
    assert!(result["sides"][0]["figures"].is_null());
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_round_something_else_disturbed_is_repeated_once() {
    let t = setup().await;
    // The second call of the first round meets another request.
    t.file("busy-call", "2");
    t.begin(None).await;
    let result = t.finished_stored().await;
    assert_eq!(result["sides"][0]["figures"]["disturbed"], false, "{result}");
    assert_eq!(spread(&result, 0, "long_write").3, 3);
    // The warm-up, 3 rounds of 3, and the first round once more.
    assert_eq!(t.chats().len(), 13);

    t.file("busy-every-call", "");
    t.begin(None).await;
    let result = t.finished_stored().await;
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(result["sides"][0]["figures"]["disturbed"], true, "{result}");
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_chat_turn_to_the_server_disturbs_the_round() {
    let t = setup().await;
    t.file("hold", "");
    t.begin(None).await;
    t.until_step("warm-up").await;
    // A reply TOOL is writing holds its reservation.
    let chat = crate::providers::GenerationRequest {
        provider: "llamacpp".into(),
        model_id: "tiny-q4.gguf".into(),
        endpoint: t.host.status().await.endpoint,
        privacy_class: "local_only".into(),
        explanation_level: "Standard".into(),
        messages: Vec::new(),
        temperature: 0.0,
        max_tokens: 16,
        context_limit: 4096,
    };
    let run = crate::spend::Run::start("owner", crate::spend::RunLimits { max_usd: 1.0, max_steps: 8 });
    let permit = crate::spend::reserve(&t.state.db, &run, &chat).unwrap();
    std::fs::remove_file(t.bin.join("hold")).unwrap();
    let result = t.finished().await;
    assert_eq!(result["sides"][0]["figures"]["disturbed"], true, "{result}");
    drop(permit);
    t.host.stop(&t.state.db, "owner").await;
}

/// Start a check of the model on the same server, held at its first request.
async fn held_check(t: &T) -> Router {
    t.file("hold-others", "");
    let owner = crate::principal::resolve(&t.state.db, ROOT, ROOT).unwrap();
    let checks = crate::engine_conformance::test_routes(t.host.clone()).layer(Extension(owner)).with_state(t.state.clone());
    let body = json!({ "sha256": t.sha() }).to_string();
    let (code, reply) = call(&checks, "POST", "/engine-check", ROOT, Some(body)).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
    for _ in 0..600 {
        if !t.chats_text().is_empty() {
            return checks;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the check asked nothing");
}

#[tokio::test]
async fn a_check_of_the_model_disturbs_the_round() {
    let t = setup().await;
    // The server does not say how busy it is, and a check writes no ledger row.
    t.file("no-load", "");
    let checks = held_check(&t).await;
    t.begin(None).await;
    let result = t.finished().await;
    assert_eq!(result["sides"][0]["figures"]["disturbed"], true, "{result}");
    let (_, _) = call(&checks, "POST", "/engine-check/cancel", ROOT, None).await;
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_comparison_that_restarts_the_server_ends_a_check_early() {
    let t = setup().await;
    let checks = held_check(&t).await;
    t.begin(Some(json!({ "parallel": 2 }))).await;
    t.finished().await;
    for _ in 0..600 {
        let (_, view) = call(&checks, "GET", "/engine-check", ROOT, None).await;
        if view["running"].is_null() {
            let run = &view["runs"][0];
            assert_eq!(run["state"], "ended_early", "{view}");
            assert_eq!(run["results"][0]["outcome"], "not_tested", "{view}");
            assert_eq!(run["results"][0]["note"], "The server stopped during this check.", "{view}");
            // Kept with the settings it began under, never those of B.
            assert!(run["settings"]["parallel"].is_null(), "{view}");
            t.host.stop(&t.state.db, "owner").await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the check did not end");
}

#[tokio::test]
async fn a_server_that_does_not_say_how_busy_it_is_is_said() {
    let t = setup().await;
    t.file("no-load", "");
    t.begin(None).await;
    let result = t.finished().await;
    assert_eq!(result["sides"][0]["figures"]["could_tell"], false, "{result}");
    assert_eq!(result["sides"][0]["figures"]["disturbed"], false);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn one_at_a_time_and_cancel_leaves_the_server_alone() {
    let t = setup().await;
    t.file("hold", "");
    t.begin(None).await;
    let (code, reply) = t.post(json!({ "sha256": t.sha() })).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(reply["error"], BUSY);
    let id = t.get().await["running"]["id"].as_str().unwrap().to_string();
    let (code, _) = call(&t.app, "DELETE", &format!("/engine-measure/{id}"), ROOT, None).await;
    assert_eq!(code, StatusCode::CONFLICT, "a running measurement was removed");
    t.cancel().await;
    let result = t.finished().await;
    assert_eq!(result["state"], "cancelled", "{result}");
    assert!(result["sides"][0]["figures"].is_null());
    assert_eq!(t.starts().len(), 1);
    std::fs::remove_file(t.bin.join("hold")).unwrap();

    let (code, view) = call(&t.app, "DELETE", &format!("/engine-measure/{id}"), ROOT, None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(view["results"], json!([]));
    let (code, _) = call(&t.app, "DELETE", &format!("/engine-measure/{id}"), ROOT, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_gateway_restart_leaves_an_unfinished_one_ended_early() {
    let t = setup().await;
    t.file("hold", "");
    t.begin(None).await;
    let later = app_for(&t.state, Measurer::new(t.host.clone()));
    let (_, view) = call(&later, "GET", "/engine-measure", ROOT, None).await;
    assert!(view["running"].is_null());
    assert_eq!(view["results"][0]["state"], "ended_early", "{view}");
    assert!(view["results"][0]["sides"][0]["figures"].is_null());
    t.cancel().await;
    t.finished().await;
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn figures_from_another_file_program_or_setting_are_not_current() {
    let t = setup().await;
    t.begin(None).await;
    t.finished().await;
    let other = |view: &Value| view["results"][0]["sides"][0]["other"].as_str().unwrap_or("").to_string();

    let mut req = t.request();
    req.parallel = Some(2);
    t.restart_as(req).await;
    let view = t.get().await;
    assert_eq!(view["results"][0]["sides"][0]["current"], false);
    assert_eq!(other(&view), "Measured with other settings.");

    // The same choices again: current.
    t.restart_as(t.request()).await;
    assert_eq!(t.get().await["results"][0]["sides"][0]["current"], true);

    let mut req = t.request();
    req.top_k = Some(40);
    assert_eq!(changed(&choices(&t.request()), &choices(&req)), ["Top-k: not set → 40"]);
    t.restart_as(req).await;
    assert_eq!(other(&t.get().await), "Measured with other settings.");

    install(&t.dir.path().join("bin2"));
    let mut req = t.request();
    req.program = t.dir.path().join("bin2").join(PROGRAM).to_string_lossy().into_owned();
    t.restart_as(req).await;
    assert_eq!(other(&t.get().await), "Measured with another program.");

    t.host.stop(&t.state.db, "owner").await;
    let view = t.get().await;
    assert!(view["results"][0]["sides"][0]["current"].is_null(), "{view}");

    std::fs::write(&t.model, build_test_gguf(Some("{{ messages }} other"), &[])).unwrap();
    model_integrity::observe(&t.state.db, &t.model).unwrap();
    // The owner accepts the new contents.
    let path = t.model.to_string_lossy().into_owned();
    t.state.db.with_conn(|c| Ok(c.execute("DELETE FROM model_files WHERE path = ?1", [path])?)).unwrap();
    model_integrity::observe(&t.state.db, &t.model).unwrap();
    t.start(t.request()).await;
    assert_eq!(other(&t.get().await), "Measured with another model file.");
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn every_short_and_every_long_prompt_has_a_tag_of_its_own() {
    let t = setup().await;
    // One round is repeated, so attempts differ too.
    t.file("busy-call", "2");
    t.begin(None).await;
    t.finished_stored().await;
    let chats = t.chats();
    let (short, long): (Vec<_>, Vec<_>) = chats.iter().partition(|(_, user)| user == calls::SHORT_PROMPT);
    assert_eq!((short.len(), long.len()), (5, 8));
    // What differs comes first: the system message, not the prompt's end.
    let mut tags: Vec<&String> = short.iter().map(|(system, _)| system).collect();
    tags.sort();
    tags.dedup();
    assert_eq!(tags.len(), 5, "two short prompts were the same: {tags:?}");
    // Each long prompt is sent twice in a row, and no other time.
    let mut pairs: Vec<&String> = long.chunks(2).map(|pair| {
        assert_eq!(pair[0], pair[1]);
        &pair[0].0
    })
    .collect();
    pairs.sort();
    pairs.dedup();
    assert_eq!(pairs.len(), 4, "two rounds sent the same long prompt: {pairs:?}");
    assert!(chats.iter().all(|(system, _)| system.contains("Note ")));
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_reading_speed_from_too_few_tokens_is_not_given() {
    let t = setup().await;
    t.file("few-read", "");
    t.begin(Some(json!({ "parallel": 2 }))).await;
    let result = t.finished().await;
    let read = row(&result, 0, "long_read");
    assert!(read["median"].is_null() && read["runs"] == 0, "{read}");
    assert_eq!(read["note"], "too few tokens were read to give a speed");
    assert_eq!(
        verdict(&result, "long_read"),
        "Long prompt: reading speed: Not compared: too few tokens were read to give a speed."
    );
    // There is no reading speed for the short prompt at all.
    let rows = result["sides"][0]["figures"]["rows"].as_array().unwrap();
    assert!(rows.iter().all(|r| r["key"] != "short_read"));
    assert_eq!(report::read_speed(63, 5.0), (None, true));
    assert_eq!(report::read_speed(64, 5.0), (Some(5.0), false));
    t.host.stop(&t.state.db, "owner").await;
}
#[tokio::test]
async fn a_measurement_under_local_only_stays_here_and_shows_no_key() {
    let t = setup().await;
    let lock = serde_json::json!({ "enabled": true });
    t.state.db.set_setting(crate::privacy::LOCK_SETTING_KEY, &lock, true).unwrap();
    assert!(crate::privacy::local_only_locked(&t.state.db));
    let endpoint = t.host.status().await.endpoint.unwrap();
    assert!(endpoint.starts_with("http://127.0.0.1:"), "{endpoint}");
    t.begin(Some(json!({ "gpu_layers": 7 }))).await;
    let result = t.finished().await;
    // Both the figures of A and the note of B's refusal are there.
    assert_eq!(spread(&result, 0, "long_write").3, 3, "{result}");
    assert_eq!(t.chats().len(), 10);
    // The first server, B's, and the one with the old settings again.
    let keys: Vec<String> =
        std::fs::read_to_string(t.bin.join("key")).unwrap().lines().map(String::from).collect();
    assert_eq!(keys.len(), 3, "{keys:?}");
    assert!(keys.iter().all(|k| k.len() >= 32));
    let answer = t.get().await.to_string();
    let rows: String = t
        .state
        .db
        .with_conn(|c| {
            Ok(c.query_row(
                "SELECT quote(id) || quote(note) || quote(settings_a) || quote(settings_b) || quote(figures_a)
                        || quote(figures_b) || quote(program) || quote(version) || quote(model_name)
                 FROM engine_measurements",
                [],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert!(rows.contains("out of memory") || rows.contains("changed setting"), "{rows}");
    for key in &keys {
        assert!(!answer.contains(key) && !rows.contains(key), "a key was kept or shown");
    }
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_value_out_of_range_is_refused_before_anything_stops() {
    let t = setup().await;
    let body = json!({ "sha256": t.sha(), "change": { "parallel": 99 }, "confirm_restart": true });
    let (code, reply) = t.post(body).await;
    assert_eq!(code, StatusCode::BAD_REQUEST, "{reply}");
    assert!(t.chats().is_empty());
    assert_eq!(t.starts().len(), 1);
    t.assert_old_settings_run().await;
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_swap_that_ends_unexpectedly_still_goes_back() {
    let t = setup().await;
    t.host.panic_in_next_swap();
    t.begin(Some(json!({ "parallel": 2 }))).await;
    let result = t.finished().await;
    assert_eq!(result["state"], "failed", "{result}");
    assert_eq!(result["note"], "The measurement ended unexpectedly. The old settings are running again.");
    t.assert_old_settings_run().await;
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn the_owners_stop_while_b_is_checked_before_its_start_is_told_as_that() {
    let t = setup().await;
    let (reached, go) = t.host.hold_next_check();
    t.begin(Some(json!({ "parallel": 2 }))).await;
    tokio::task::spawn_blocking(move || reached.recv_timeout(Duration::from_secs(30))).await.unwrap().unwrap();
    t.host.stop(&t.state.db, "owner").await;
    go.send(()).unwrap();
    let result = t.finished().await;
    let note = result["note"].as_str().unwrap();
    assert!(note.starts_with("The server was stopped or restarted while measuring."), "{note}");
    assert!(!note.contains("changed setting:"), "{note}");
    assert!(note.contains("so TOOL left it as it is"), "{note}");
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert_eq!(t.starts().len(), 1);
}

// --- Comparing ---

#[tokio::test]
async fn a_comparison_says_what_b_changes_and_puts_the_old_settings_back() {
    let t = setup().await;
    t.begin(Some(json!({ "parallel": 2 }))).await;
    let result = t.finished().await;
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(result["note"], "The old settings are running again.");
    assert_eq!(result["changed"], json!(["Parallel slots: 1 → 2"]));
    assert_eq!(spread(&result, 1, "long_write"), (120.0, 118.0, 122.0, 3));
    assert_eq!(verdict(&result, "long_write"), "Long prompt: writing speed: 18 % faster with B (3 runs each).");
    assert_eq!(verdict(&result, "long_read"), "Long prompt: reading speed: No clear difference.");
    assert_eq!(t.starts().len(), 3);
    assert!(t.starts()[1].contains("--parallel 2"));
    t.assert_old_settings_run().await;
    // Nothing was saved for the model.
    let saved: i64 = t
        .state
        .db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM engine_model_settings", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(saved, 0);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_refused_second_start_puts_the_old_settings_back() {
    let t = setup().await;
    t.begin(Some(json!({ "gpu_layers": 7 }))).await;
    let result = t.finished().await;
    assert_eq!(result["state"], "failed", "{result}");
    let note = result["note"].as_str().unwrap();
    assert!(note.contains("did not start with the changed setting"), "{note}");
    assert!(note.ends_with("The old settings are running again."), "{note}");
    // A's finished figures stay; B has none.
    assert_eq!(spread(&result, 0, "long_write").3, 3);
    assert!(result["sides"][1]["figures"].is_null());
    assert_eq!(result["verdicts"], json!([]));
    t.assert_old_settings_run().await;
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn cancel_while_the_second_server_loads_puts_the_old_settings_back() {
    let t = setup().await;
    t.begin(Some(json!({ "gpu_layers": 8 }))).await;
    t.until_step("Loading the model with the changed setting").await;
    t.cancel().await;
    let result = t.finished().await;
    assert_eq!(result["state"], "cancelled", "{result}");
    assert_eq!(result["note"], "The old settings are running again.");
    t.assert_old_settings_run().await;
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn cancel_while_b_is_measured_puts_the_old_settings_back() {
    let t = setup().await;
    t.file("hold-b", "");
    t.begin(Some(json!({ "parallel": 2 }))).await;
    t.until_step("Measuring B").await;
    t.cancel().await;
    let result = t.finished().await;
    assert_eq!(result["state"], "cancelled", "{result}");
    assert_eq!(result["note"], "The old settings are running again.");
    t.assert_old_settings_run().await;
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn going_back_that_fails_is_told_and_nothing_more_is_done() {
    let t = setup().await;
    t.file("break-restore", "");
    t.begin(Some(json!({ "parallel": 2 }))).await;
    let result = t.finished().await;
    assert_eq!(result["state"], "not_restored", "{result}");
    let note = result["note"].as_str().unwrap();
    assert!(note.starts_with("TOOL could not go back to your old settings:"), "{note}");
    assert!(!note.contains("running again"), "{note}");
    assert_ne!(t.host.status().await.state, Phase::Ready);
    // What was measured stays.
    assert_eq!(spread(&result, 1, "long_write").3, 3);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn the_owners_stop_while_the_second_server_loads_stands() {
    let t = setup().await;
    t.begin(Some(json!({ "gpu_layers": 8 }))).await;
    t.until_step("Loading the model with the changed setting").await;
    t.until_starts(2).await;
    t.host.stop(&t.state.db, "owner").await;
    let result = t.finished().await;
    assert_eq!(result["state"], "failed", "{result}");
    assert!(result["note"].as_str().unwrap().contains("so TOOL left it as it is"), "{result}");
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert_eq!(t.starts().len(), 2, "something was started after the stop");
}

#[tokio::test]
async fn the_owners_stop_while_the_old_settings_come_back_stands() {
    let t = setup().await;
    t.file("slow-restore", "");
    t.begin(Some(json!({ "parallel": 2 }))).await;
    t.until_step("Going back").await;
    t.until_starts(3).await;
    t.host.stop(&t.state.db, "owner").await;
    let result = t.finished().await;
    assert!(result["note"].as_str().unwrap().contains("so TOOL left it as it is"), "{result}");
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert_eq!(t.starts().len(), 3);
}

/// The setup, its server started again with a vision file, which is returned.
async fn setup_with_vision() -> (T, PathBuf) {
    let t = setup().await;
    let vision = t.model.with_file_name("vision-mmproj.gguf");
    std::fs::write(&vision, build_test_gguf(Some("{{ vision }}"), &[])).unwrap();
    let sha = model_integrity::observe(&t.state.db, &vision).unwrap().sha256;
    let mut req = t.request();
    req.vision_sha256 = Some(sha);
    t.restart_as(req).await;
    (t, vision)
}

#[tokio::test]
async fn a_vision_file_gone_before_the_change_leaves_the_server_and_says_so() {
    let (t, vision) = setup_with_vision().await;
    let count = crate::engine_host::start_count(Some(&t.host));
    t.file("hold", "");
    t.begin(Some(json!({ "parallel": 2 }))).await;
    t.until_step("warm-up").await;
    std::fs::remove_file(&vision).unwrap();
    std::fs::remove_file(t.bin.join("hold")).unwrap();
    let result = t.finished().await;
    assert_eq!(result["state"], "failed", "{result}");
    let note = result["note"].as_str().unwrap();
    assert!(note.starts_with("The comparison was not made and nothing was stopped:"), "{note}");
    assert!(!note.contains("could not go back"), "{note}");
    assert_eq!(spread(&result, 0, "long_write").3, 3);
    assert_eq!(crate::engine_host::start_count(Some(&t.host)), count, "the server was stopped or started");
    assert_eq!(t.host.status().await.state, Phase::Ready);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_vision_file_gone_while_b_is_measured_says_what_still_runs() {
    let (t, vision) = setup_with_vision().await;
    t.file("hold-b", "");
    t.begin(Some(json!({ "parallel": 2 }))).await;
    t.until_step("Measuring B").await;
    std::fs::remove_file(&vision).unwrap();
    std::fs::remove_file(t.bin.join("hold-b")).unwrap();
    let result = t.finished().await;
    assert_eq!(result["state"], "not_restored", "{result}");
    let note = result["note"].as_str().unwrap();
    assert!(note.ends_with("It still runs with the changed setting."), "{note}");
    assert_eq!(t.host.status().await.state, Phase::Ready);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn the_owners_stop_while_measuring_stands() {
    let t = setup().await;
    t.file("hold", "");
    t.begin(Some(json!({ "parallel": 2 }))).await;
    t.until_step("warm-up").await;
    t.host.stop(&t.state.db, "owner").await;
    std::fs::remove_file(t.bin.join("hold")).unwrap();
    let result = t.finished().await;
    assert_eq!(result["state"], "failed", "{result}");
    assert_eq!(result["note"], "The server was stopped or restarted while measuring.");
    assert_eq!(t.host.status().await.state, Phase::Stopped);
    assert_eq!(t.starts().len(), 1);
}

// --- Requests ---

#[tokio::test]
async fn only_one_changed_setting_and_known_fields_are_taken() {
    let t = setup().await;
    let sha = t.sha();
    let with = |change: Value| json!({ "sha256": sha, "change": change, "confirm_restart": true });
    for (body, code, why) in [
        (json!({ "sha256": sha, "extra": 1 }), 400, UNREADABLE),
        (json!([sha, null, false]), 400, UNREADABLE),
        (with(json!({ "threads": 4 })), 400, UNREADABLE),
        (with(json!([4096])), 400, UNREADABLE),
        (with(json!({ "parallel": 2, "gpu_layers": 3 })), 400, ONE_SETTING),
        (with(json!({})), 400, ONE_SETTING),
        (with(json!({ "parallel": 1 })), 400, SAME_SETTING),
        (with(json!({ "cache_ram_mib": 1024 })), 400, SAME_SETTING),
        (json!({ "sha256": sha, "change": { "parallel": 2 } }), 409, CONFIRM),
        (json!({ "sha256": "0".repeat(64) }), 409, OTHER_MODEL),
    ] {
        let (got, reply) = t.post(body.clone()).await;
        assert_eq!((got.as_u16(), reply["error"].as_str()), (code, Some(why)), "{body}");
    }
    assert_eq!(t.starts().len(), 1);
    assert_eq!(t.get().await["results"], json!([]));
    t.host.stop(&t.state.db, "owner").await;
    let (code, reply) = t.post(json!({ "sha256": sha })).await;
    assert_eq!((code, reply["error"].as_str()), (StatusCode::CONFLICT, Some(NOT_RUNNING)));
}

#[tokio::test]
async fn only_the_owner_can_use_the_routes() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = app_state(dir.path());
    let app = crate::api::build_router(state.clone());
    assert_eq!(call(&app, "GET", "/api/engine-measure", ROOT, None).await.0, StatusCode::OK);

    let session = json!({ "session_id": "s1", "agent_id": "a1" }).to_string();
    let (code, agent) = call(&app, "POST", "/api/principals/agents", ROOT, Some(session)).await;
    assert!(code.is_success(), "{agent}");
    let device = json!({ "name": "phone", "scopes": ["read_approvals"] }).to_string();
    let (code, phone) = call(&app, "POST", "/api/principals/devices", ROOT, Some(device)).await;
    assert!(code.is_success(), "{phone}");

    let routes = [
        ("GET", "/engine-measure"),
        ("POST", "/engine-measure"),
        ("POST", "/engine-measure/cancel"),
        ("DELETE", "/engine-measure/x"),
    ];
    let body = json!({ "sha256": "x" }).to_string();
    for token in [agent["token"].as_str().unwrap(), phone["token"].as_str().unwrap()] {
        let caller = crate::principal::resolve(&state.db, ROOT, token).unwrap();
        // The handlers refuse on their own, without the middleware.
        let bare = routes_with(Measurer::new(engine_host::handle(None)))
            .layer(Extension(caller))
            .with_state(state.clone());
        for (method, path) in routes {
            let sent = (method == "POST").then(|| body.clone());
            let (code, _) = call(&app, method, &format!("/api{path}"), token, sent.clone()).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{method} {path}");
            let (code, _) = call(&bare, method, path, token, sent).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "handler {method} {path}");
        }
    }
    let (code, _) = call(&app, "GET", "/api/engine-measure", "not-a-token", None).await;
    assert_eq!(code, StatusCode::UNAUTHORIZED);
}

// --- Several requests at once ---

impl T {
    /// Measure with several at once and wait. The routes are not asked
    /// meanwhile, so only the measurement asks the stand-in how busy it is.
    async fn measured_together(&self) -> Value {
        let (code, reply) = self.post(json!({ "sha256": self.sha(), "together": true })).await;
        assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
        self.finished_stored().await
    }

    fn together_chats(&self) -> usize {
        self.chats().iter().filter(|(_, user)| user == calls::TOGETHER_PROMPT).count()
    }
}

async fn with_slots(slots: u32) -> T {
    setup_with(|r| r.parallel = Some(slots)).await
}

fn levels(result: &Value) -> Vec<Value> {
    result["sides"][0]["figures"]["together"]["levels"].as_array().cloned().unwrap_or_else(|| panic!("{result}"))
}

#[tokio::test]
async fn several_at_once_overlap_and_give_the_speed_of_each_request() {
    let t = with_slots(4).await;
    let result = t.measured_together().await;
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(result["sides"][0]["figures"]["together"]["slots"], 4);
    let all = levels(&result);
    let speeds: Vec<(u64, u64, f64, f64, f64)> = all
        .iter()
        .map(|l| {
            let n = |name: &str| l[name].as_f64().unwrap_or_else(|| panic!("{name}: {l}"));
            (l["level"].as_u64().unwrap(), l["speeds"].as_u64().unwrap(), n("speed_median"), n("speed_min"), n("speed_max"))
        })
        .collect();
    assert_eq!(speeds, [(1, 3, 100.0, 100.0, 100.0), (2, 6, 91.0, 90.0, 92.0), (4, 12, 73.0, 70.0, 76.0)]);
    for l in &all {
        assert_eq!(l["overlapped"], true, "{l}");
        // The measurement's own calls are not somebody else's.
        assert_eq!(l["disturbed"], false, "{l}");
        assert_eq!(l["could_tell"], true, "{l}");
        assert!(l["failed"].is_null() && l["time_max"].as_f64() >= l["time_median"].as_f64(), "{l}");
    }
    assert_eq!(t.together_chats(), 21);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn levels_never_go_above_the_slots_and_without_them_none_is_run() {
    let t = with_slots(2).await;
    let result = t.measured_together().await;
    let run: Vec<u64> = levels(&result).iter().map(|l| l["level"].as_u64().unwrap()).collect();
    assert_eq!(run, [1, 2], "{result}");

    t.restart_as(t.request()).await;
    let result = t.measured_together().await;
    let together = &result["sides"][0]["figures"]["together"];
    assert_eq!(together["not_run"], "Not run: the server has 1 slot, so it answers one request at a time.");
    assert_eq!(together["levels"], json!([]));

    t.file("no-slots", "");
    let result = t.measured_together().await;
    let together = &result["sides"][0]["figures"]["together"];
    assert_eq!(together["not_run"], "Not run: the server did not say how many slots it has.");
    assert!(together["slots"].is_null());

    // Not asked for: not measured.
    let before = t.together_chats();
    t.begin(None).await;
    let result = t.finished().await;
    assert!(result["sides"][0]["figures"]["together"].is_null(), "{result}");
    assert_eq!(t.together_chats(), before);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn another_request_on_the_server_during_a_level_is_said() {
    let t = with_slots(2).await;
    t.file("foreign", "");
    let result = t.measured_together().await;
    assert_eq!(result["sides"][0]["figures"]["disturbed"], false, "{result}");
    assert!(levels(&result).iter().all(|l| l["disturbed"] == true), "{result}");
    // Each round once more.
    assert_eq!(t.together_chats(), 18);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_chat_turn_during_a_level_is_not_one_of_its_own_calls() {
    let t = with_slots(2).await;
    t.file("hold-level", "");
    let (code, reply) = t.post(json!({ "sha256": t.sha(), "together": true })).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
    t.until_step("1 at once").await;
    let chat = crate::providers::GenerationRequest {
        provider: "llamacpp".into(),
        model_id: "tiny-q4.gguf".into(),
        endpoint: t.host.status().await.endpoint,
        privacy_class: "local_only".into(),
        explanation_level: "Standard".into(),
        messages: Vec::new(),
        temperature: 0.0,
        max_tokens: 16,
        context_limit: 4096,
    };
    let run = crate::spend::Run::start("owner", crate::spend::RunLimits { max_usd: 1.0, max_steps: 8 });
    let permit = crate::spend::reserve(&t.state.db, &run, &chat).unwrap();
    std::fs::remove_file(t.bin.join("hold-level")).unwrap();
    let result = t.finished_stored().await;
    assert_eq!(levels(&result)[0]["disturbed"], true, "{result}");
    drop(permit);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn cancel_during_several_at_once_ends_them_all() {
    // Four slots, so that a level would come after the one cancelled.
    let t = with_slots(4).await;
    t.file("hold-level", "2");
    let (code, reply) = t.post(json!({ "sha256": t.sha(), "together": true })).await;
    assert_eq!(code, StatusCode::ACCEPTED, "{reply}");
    let open = || {
        let text = t.chats_text();
        text.lines().filter(|l| l.contains("-A-l2-")).count()
    };
    for _ in 0..1200 {
        if open() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(open(), 2, "the stand-in never had both calls");
    t.cancel().await;
    let result = t.finished().await;
    assert_eq!(result["state"], "cancelled", "{result}");
    assert!(result["sides"][0]["figures"].is_null());

    // The stand-in, still holding them, sees both connections end.
    let ended = || std::fs::read_to_string(t.bin.join("ended")).unwrap_or_default();
    for _ in 0..1200 {
        if ended().lines().count() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut calls: Vec<String> = ended().lines().map(String::from).collect();
    calls.sort();
    assert!(calls.len() == 2 && calls[0].ends_with("-c0") && calls[1].ends_with("-c1"), "{calls:?}");
    // Level 1's three calls and these two: nothing was begun afterwards.
    assert_eq!(t.together_chats(), 5, "{:?}", t.chats());
    let reserved: i64 = t
        .state
        .db
        .with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM spend_ledger WHERE status = 'reserved'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(reserved, 0);
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_failed_request_fails_its_level_and_keeps_the_rest() {
    let t = with_slots(2).await;
    t.file("fail-level", "");
    let result = t.measured_together().await;
    assert_eq!(result["state"], "done", "{result}");
    assert_eq!(spread(&result, 0, "long_write").3, 3);
    let all = levels(&result);
    assert_eq!(all[0]["speeds"], 3, "{result}");
    assert!(all[1]["failed"].as_str().is_some_and(|w| w.starts_with("The server did not answer:")), "{result}");
    assert!(all[1]["speed_median"].is_null() && all[1]["speeds"] == 0, "{result}");
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn a_speed_from_too_few_written_tokens_is_not_given() {
    let t = with_slots(2).await;
    t.file("few-written", "");
    let result = t.measured_together().await;
    for l in levels(&result) {
        assert!(l["speed_median"].is_null() && l["speeds"] == 0 && l["too_few"] == true, "{l}");
        assert!(l["time_median"].is_number(), "{l}");
    }
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn requests_answered_one_after_another_are_not_counted_as_together() {
    let t = with_slots(2).await;
    t.file("serial", "");
    let result = t.measured_together().await;
    assert_eq!(levels(&result)[1]["overlapped"], false, "{result}");
    t.host.stop(&t.state.db, "owner").await;
}

#[tokio::test]
async fn without_the_servers_count_the_call_times_show_the_overlap() {
    let t = with_slots(2).await;
    t.file("no-load", "");
    let result = t.measured_together().await;
    let two = &levels(&result)[1];
    assert_eq!((two["overlapped"].as_bool(), two["could_tell"].as_bool()), (Some(true), Some(false)), "{result}");
    t.host.stop(&t.state.db, "owner").await;
}

#[test]
fn figures_stored_before_several_at_once_read_as_not_measured() {
    let old = r#"{"rows":[],"long_chars":0,"long_tokens":null,"long_tokens_estimated":false,
        "shortened":false,"long_skipped":null,"disturbed":false,"could_tell":true}"#;
    let read: Figures = serde_json::from_str(old).unwrap();
    assert!(read.together.is_none());
}

#[test]
fn the_middle_of_an_even_number_of_values_is_rounded() {
    let sample = |write: f64, total_ms: f64| report::Sample {
        write: Some(write),
        written: Some(100),
        total_ms,
        ..Default::default()
    };
    let level = report::level(2, &[sample(54.8, 500.2), sample(54.9, 501.4)]);
    let speed = level.speed_median.unwrap();
    assert_eq!(speed, (speed * 10.0).round() / 10.0, "more than one decimal");
    assert!((speed - 54.85).abs() < 0.06, "{speed}");
    assert_eq!(level.time_median, Some(501.0));
}

#[test]
fn levels_are_compared_only_where_both_are_whole_and_slots_match() {
    let level = |speed: f64| report::Level {
        level: 2,
        speed_median: Some(speed),
        speed_min: Some(speed),
        speed_max: Some(speed),
        speeds: 6,
        time_median: Some(500.0),
        time_min: Some(500.0),
        time_max: Some(500.0),
        times: 6,
        overlapped: true,
        ..Default::default()
    };
    let side = |slots: u64, level: report::Level| Figures {
        together: Some(report::Together { slots: Some(slots), not_run: None, levels: vec![level] }),
        ..Default::default()
    };
    let a = side(2, level(100.0));
    assert_eq!(
        texts(&a, &side(2, level(120.0))),
        [
            "2 at once: writing speed per request: 20 % faster with B (6 values each).",
            "2 at once: total time: No clear difference.",
        ]
    );
    let not = |other: Figures| texts(&a, &other)[0].clone();
    assert_eq!(
        not(side(4, level(120.0))),
        "Several at once: Not compared: A and B ran with different numbers of slots."
    );
    let change = |edit: fn(&mut report::Level)| {
        let mut other = level(120.0);
        edit(&mut other);
        not(side(2, other))
    };
    let said = "2 at once: writing speed per request: Not compared:";
    assert_eq!(change(|l| l.failed = Some("x".into())), format!("{said} a request failed."));
    assert_eq!(change(|l| l.disturbed = true), format!("{said} something else used the model while measuring."));
    assert_eq!(
        change(|l| l.overlapped = false),
        format!("{said} not all requests were seen being answered at the same time.")
    );
    assert_eq!(change(|l| l.too_few = true), format!("{said} too few tokens were written to give a speed."));
    assert_eq!(change(|l| l.speeds = 5), format!("{said} unknown."));
    // One side without the part: nothing is said about levels.
    assert!(texts(&a, &Figures::default()).is_empty());
}

// --- What two sides say ---

fn figures(values: [f64; 3], long_chars: usize) -> Figures {
    let mut sorted = values;
    sorted.sort_by(f64::total_cmp);
    let row = |key: &str| Row {
        key: key.into(),
        label: key.into(),
        unit: if key.ends_with("total") { "ms" } else { "tok_per_sec" }.into(),
        median: Some(sorted[1]),
        min: Some(sorted[0]),
        max: Some(sorted[2]),
        runs: 3,
        note: None,
    };
    Figures { rows: vec![row("short_write"), row("long_total")], long_chars, ..Default::default() }
}

fn texts(a: &Figures, b: &Figures) -> Vec<String> {
    report::verdicts(a, b).into_iter().map(|v| v.text).collect()
}

#[test]
fn overlapping_ranges_are_no_clear_difference_and_nothing_unknown_is_compared() {
    let a = figures([100.0, 110.0, 120.0], 6000);
    // The medians differ by 9 %, but the ranges meet.
    let b = figures([120.0, 120.0, 130.0], 6000);
    assert_eq!(texts(&a, &b), ["short_write: No clear difference.", "long_total: No clear difference."]);
    let b = figures([121.0, 132.0, 140.0], 6000);
    assert_eq!(
        texts(&a, &b),
        ["short_write: 20 % faster with B (3 runs each).", "long_total: 20 % longer with B (3 runs each)."]
    );
    assert_eq!(texts(&b, &a)[0], "short_write: 17 % slower with B (3 runs each).");

    let other_length = figures([121.0, 132.0, 140.0], 2000);
    assert_eq!(texts(&a, &other_length)[1], "long_total: Not compared: A and B used different long prompts.");

    let mut missing = b.clone();
    missing.rows[0].runs = 2;
    assert_eq!(texts(&a, &missing)[0], "short_write: Not compared: unknown.");

    let disturbed = Figures { disturbed: true, ..b };
    assert_eq!(texts(&a, &disturbed), ["No comparison: something else used the model while measuring."]);
}
