use super::checks::{judge, judge_context_floor, lost, Check, Outcome, ALL, CONTEXT_FLOOR_64K};
use super::*;
use crate::db::Database;
use crate::engine_host::ask::{Lost, Reply};
use crate::engine_host::{model_id_of, HostConfig, Phase, StartRequest};
use crate::model_integrity::{self, scanner::build_test_gguf};
use axum::body::Body;
use axum::http::Request;
use std::path::{Path as FsPath, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tower::ServiceExt;

const ROOT: &str = "root-token-for-engine-check-tests";

#[path = "picture_tests.rs"]
mod pictures;

fn program_name() -> &'static str {
    if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    }
}

/// The stand-in server, compiled once per test run.
fn fake() -> &'static FsPath {
    static BIN: OnceLock<(tempfile::TempDir, PathBuf)> = OnceLock::new();
    &BIN.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("fake_engine.rs");
        std::fs::write(&source, include_str!("testdata/fake_engine.rs")).unwrap();
        let out = dir.path().join(program_name());
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
        let status = std::process::Command::new(rustc)
            .args(["--edition", "2021", "-o"])
            .arg(&out)
            .arg(&source)
            .status()
            .expect("rustc runs");
        assert!(status.success(), "the stand-in server must build");
        (dir, out)
    })
    .1
}

fn install(root: &FsPath, name: &str) -> PathBuf {
    let bin = root.join(name);
    std::fs::create_dir_all(&bin).unwrap();
    let to = bin.join(program_name());
    // A link, not a copy: a freshly written program can be "busy" on Linux.
    if std::fs::hard_link(fake(), &to).is_err() {
        std::fs::copy(fake(), &to).unwrap();
    }
    bin
}

fn app_state(data: &FsPath) -> AppState {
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

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<&str>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {token}"));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

/// A started stand-in server and the check routes over it.
pub(crate) struct Rig {
    state: AppState,
    pub(crate) host: Host,
    bin: PathBuf,
    second_bin: PathBuf,
    model: PathBuf,
    checker: Checker,
    app: Router,
    _dir: crate::test_folders::Folder,
}

fn app_for(state: &AppState, checker: Checker) -> Router {
    let owner = crate::principal::resolve(&state.db, ROOT, ROOT).unwrap();
    routes_with(checker).layer(Extension(owner)).with_state(state.clone())
}

impl Rig {
    pub(crate) async fn with_limits(limits: Limits) -> Rig {
        let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let state = app_state(&data);
        let models = dir.path().join("models");
        std::fs::create_dir_all(&models).unwrap();
        let model = models.join("tiny-q4.gguf");
        std::fs::write(&model, build_test_gguf(Some("{{ messages }}"), &[])).unwrap();
        model_integrity::observe(&state.db, &model).unwrap();
        let bin = install(dir.path(), "bin");
        let second_bin = install(dir.path(), "bin-2");
        let host = Host::new(HostConfig {
            search_dirs: Some(vec![bin.clone(), second_bin.clone()]),
            start_deadline: Duration::from_secs(60),
            probe_timeout: Duration::from_secs(20),
            end_limit: Duration::from_secs(10),
            system_config_dirs: Vec::new(),
        });
        let checker = Checker { host: Some(host.clone()), slot: Slot::default(), limits };
        let app = app_for(&state, checker.clone());
        Rig { _dir: dir, state, host, bin, second_bin, model, checker, app }
    }

    pub(crate) async fn started() -> Rig {
        Rig::settling(Limits::default().settle).await
    }

    /// Started, with its own wait after a failed request.
    async fn settling(settle: Duration) -> Rig {
        let rig = Rig::with_limits(Limits { time: Duration::from_secs(30), answer: 64 * 1024, settle }).await;
        rig.start(rig.request()).await;
        rig
    }

    fn request(&self) -> StartRequest {
        StartRequest {
            program: self.bin.join(program_name()).to_string_lossy().into_owned(),
            model_id: model_id_of(&self.model.to_string_lossy()),
            ..Default::default()
        }
    }

    async fn start(&self, req: StartRequest) {
        let data = self.state.config.data_dir.clone();
        self.host.start(self.state.db.clone(), data, "owner".into(), req).await.expect("start");
        for _ in 0..600 {
            if self.host.status().await.state == Phase::Ready {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the stand-in server never became ready");
    }

    pub(crate) async fn restart_as_new(&self) {
        self.host.stop(&self.state.db, "owner").await;
        self.start(self.request()).await;
    }

    pub(crate) async fn stop(&self) {
        self.host.stop(&self.state.db, "owner").await;
    }

    /// What the stand-in does for this check from now on.
    fn says(&self, check: &str, reply: &str) {
        std::fs::write(self.bin.join(format!("{check}.reply")), reply).unwrap();
    }

    fn says_once(&self, check: &str, reply: &str) {
        std::fs::write(self.bin.join(format!("{check}.once")), reply).unwrap();
    }

    /// One line per chat or embedding request: check, path, key header, body.
    pub(crate) fn seen(&self) -> Vec<String> {
        std::fs::read_to_string(self.bin.join("seen")).unwrap_or_default().lines().map(String::from).collect()
    }

    async fn view(&self) -> Value {
        let (code, view) = call(&self.app, "GET", "/engine-check", ROOT, None).await;
        assert_eq!(code, StatusCode::OK, "{view}");
        view
    }

    async fn press(&self) -> (StatusCode, Value) {
        let sha = self.view().await["server"]["sha256"].as_str().unwrap_or("none").to_string();
        call(&self.app, "POST", "/engine-check", ROOT, Some(&json!({ "sha256": sha }).to_string())).await
    }

    async fn finished(&self) -> Value {
        for _ in 0..1200 {
            let view = self.view().await;
            if view["running"].is_null() {
                return view;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the check never ended");
    }

    /// Press the button and wait; the newest run.
    async fn checked(&self) -> Value {
        let (code, view) = self.press().await;
        assert_eq!(code, StatusCode::ACCEPTED, "{view}");
        self.finished().await["runs"][0].clone()
    }

    async fn until_asked(&self, requests: usize) {
        for _ in 0..600 {
            if self.seen().len() >= requests {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("the server was not asked");
    }
}

fn one<'a>(run: &'a Value, check: &str) -> &'a Value {
    run["results"].as_array().unwrap().iter().find(|r| r["check"] == check).unwrap()
}

fn outcomes(run: &Value) -> Vec<(String, String)> {
    let text = |v: &Value| v.as_str().unwrap().to_string();
    run["results"].as_array().unwrap().iter().map(|r| (text(&r["check"]), text(&r["outcome"]))).collect()
}

fn reply(status: u16, body: &str) -> Reply {
    Reply { status, body: body.as_bytes().to_vec() }
}

fn chat(message: Value) -> Reply {
    reply(200, &json!({ "choices": [{ "message": message, "finish_reason": "stop" }] }).to_string())
}

fn outcome(check: Check, r: Reply) -> Outcome {
    judge(check, &r).outcome
}

fn tool_call(name: &str, arguments: &str) -> Value {
    json!({ "type": "function", "function": { "name": name, "arguments": arguments } })
}

const CITY: &str = r#"{"city":"Paris"}"#;

#[test]
fn a_200_with_nonsense_never_works() {
    for check in ALL {
        for body in ["", "hello", "{}", "[]", r#"{"choices":[]}"#, r#"{"choices":[{"message":"hi"}]}"#, "data: hi\n\n"] {
            assert_eq!(outcome(check, reply(200, body)), Outcome::DoesNotWork, "{} {body}", check.id());
        }
    }
}

#[test]
fn a_plain_reply_needs_text() {
    assert_eq!(outcome(Check::Plain, chat(json!({ "content": "Hello" }))), Outcome::Works);
    assert_eq!(outcome(Check::Plain, chat(json!({ "content": "  " }))), Outcome::DoesNotWork);
    assert_eq!(outcome(Check::Plain, chat(json!({ "content": null }))), Outcome::DoesNotWork);
}

#[test]
fn a_limit_spent_on_thinking_is_not_tested() {
    let body = json!({ "choices": [{ "message": { "content": "", "reasoning_content": "hmm" }, "finish_reason": "length" }] });
    for check in [Check::Plain, Check::Json, Check::OneTool, Check::SeveralTools] {
        let v = judge(check, &reply(200, &body.to_string()));
        assert_eq!(v.outcome, Outcome::NotTested, "{}", check.id());
        assert!(v.note.contains("thinking"), "{}", v.note);
    }
}

#[test]
fn a_reply_cut_off_at_the_limit_is_not_tested() {
    let cut = |check, message: Value| {
        let body = json!({ "choices": [{ "message": message, "finish_reason": "length" }] });
        judge(check, &reply(200, &body.to_string()))
    };
    for (check, message) in [
        (Check::Plain, json!({ "content": "" })),
        (Check::Json, json!({ "content": "{\"fruit\":\"fi" })),
        (Check::Json, json!({ "content": "<think>The user wants a fruit" })),
        (Check::OneTool, json!({ "content": "I will look up the weather in" })),
        (Check::SeveralTools, json!({ "tool_calls": [tool_call("get_weather", "{\"city\":\"Pa")] })),
        // Arguments that look whole may have been closed by the engine.
        (Check::OneTool, json!({ "tool_calls": [tool_call("get_weather", CITY)] })),
        (Check::SeveralTools, json!({ "tool_calls": [tool_call("get_weather", CITY), tool_call("get_time", CITY)] })),
    ] {
        let v = cut(check, message.clone());
        assert_eq!(v.outcome, Outcome::NotTested, "{} {message}", check.id());
        assert_eq!(v.note, "The reply was cut off before it was complete.");
    }
    // What is whole all the same still counts.
    let whole = json!({ "content": r#"{"fruit":"fig","letters":3}"# });
    assert_eq!(cut(Check::Json, whole).outcome, Outcome::Works);
}

#[test]
fn json_needs_exactly_the_asked_fields_and_types() {
    let judged = |content: &str| outcome(Check::Json, chat(json!({ "content": content })));
    assert_eq!(judged(r#"{"fruit":"fig","letters":3}"#), Outcome::Works);
    for wrong in [
        r#"{"fruit":"fig"}"#,
        r#"{"letters":3}"#,
        r#"{"fruit":"fig","letters":3,"colour":"purple"}"#,
        r#"{"fruit":"fig","letters":"3"}"#,
        r#"{"fruit":"fig","letters":3.5}"#,
        r#"{"fruit":3,"letters":3}"#,
        r#"{"fruit":"","letters":3}"#,
        r#"["fig",3]"#,
        r#"Here it is: {"fruit":"fig","letters":3}"#,
    ] {
        assert_eq!(judged(wrong), Outcome::DoesNotWork, "{wrong}");
    }
}

#[test]
fn tool_calls_need_the_asked_names_and_arguments_that_fit() {
    let judged = |check, calls: Vec<Value>| outcome(check, chat(json!({ "tool_calls": calls })));
    let weather = || tool_call("get_weather", CITY);
    let time = || tool_call("get_time", CITY);
    assert_eq!(judged(Check::OneTool, vec![weather()]), Outcome::Works);
    assert_eq!(judged(Check::SeveralTools, vec![time(), weather()]), Outcome::Works);
    for calls in [
        vec![],
        vec![time()],
        vec![tool_call("get_weather", "city: Paris")],
        vec![tool_call("get_weather", "{}")],
        vec![tool_call("get_weather", r#"{"town":"Paris"}"#)],
        vec![tool_call("get_weather", r#"{"city":"Paris","day":"today"}"#)],
        vec![tool_call("get_weather", r#"{"city":7}"#)],
        vec![weather(), weather()],
    ] {
        assert_eq!(judged(Check::OneTool, calls.clone()), Outcome::DoesNotWork, "{calls:?}");
    }
    for calls in [vec![weather()], vec![weather(), weather()], vec![weather(), time(), time()]] {
        assert_eq!(judged(Check::SeveralTools, calls.clone()), Outcome::DoesNotWork, "{calls:?}");
    }
}

#[test]
fn a_stream_needs_several_parts_and_a_proper_end() {
    let part = "data: {\"choices\":[{\"delta\":{\"content\":\"a\"}}]}\n\n";
    let done = "data: [DONE]\n\n";
    let judged = |body: String| outcome(Check::Stream, reply(200, &body));
    let thought = "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"a\"}}]}\n\n";
    let limit = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n";
    assert_eq!(judged(format!("{part}{part}{done}")), Outcome::Works);
    assert_eq!(judged(format!("{thought}{thought}{part}{done}")), Outcome::DoesNotWork);
    assert_eq!(judged(format!("{thought}{thought}{limit}{done}")), Outcome::NotTested);
    assert_eq!(judged(format!("{part}{limit}{done}")), Outcome::NotTested);
    assert_eq!(judged(format!("{part}{part}{limit}{done}")), Outcome::Works);
    assert_eq!(judged(format!("{part}{done}")), Outcome::DoesNotWork);
    assert_eq!(judged(format!("{part}{part}")), Outcome::DoesNotWork);
    assert_eq!(judged(format!("{part}{part}{done}{part}")), Outcome::DoesNotWork);
    assert_eq!(judged(format!("{part}data: {{\"error\":{{}}}}\n\n{part}{done}")), Outcome::DoesNotWork);
}

#[test]
fn stopping_at_the_limit_needs_the_limit_and_no_longer_reply() {
    let judged = |content: &str, finish: &str, used: Value| {
        let body = json!({ "choices": [{ "message": { "content": content }, "finish_reason": finish }],
                           "usage": { "completion_tokens": used } });
        outcome(Check::Limit, reply(200, &body.to_string()))
    };
    assert_eq!(judged("one two", "length", json!(8)), Outcome::Works);
    assert_eq!(judged("one two", "length", json!(9)), Outcome::DoesNotWork);
    assert_eq!(judged("one two", "length", json!(5)), Outcome::NotTested);
    assert_eq!(judged("a b c d e f g h i", "length", json!(8)), Outcome::Works);
    assert_eq!(judged("a b c d e f g h i", "length", Value::Null), Outcome::DoesNotWork);
    assert_eq!(judged("one two", "length", Value::Null), Outcome::NotTested);
    assert_eq!(judged("one two", "stop", json!(3)), Outcome::NotTested);
    assert_eq!(judged("one two", "tool_calls", json!(3)), Outcome::DoesNotWork);
}

#[test]
fn embeddings_are_a_list_of_numbers() {
    let judged = |body: &str| judge(Check::Embeddings, &reply(200, body));
    let v = judged(r#"{"data":[{"embedding":[1,2.5,-3]}]}"#);
    assert_eq!((v.outcome, v.note.as_str()), (Outcome::Works, "A list of 3 numbers."));
    for wrong in [r#"{"data":[{"embedding":[]}]}"#, r#"{"data":[{"embedding":[1,"2"]}]}"#, r#"{"data":[{"embedding":[1,null]}]}"#] {
        assert_eq!(judged(wrong).outcome, Outcome::DoesNotWork, "{wrong}");
    }
}

#[test]
fn a_refusal_is_told_from_a_failure() {
    let judged = |status, body: &str| outcome(Check::OneTool, reply(status, body));
    for status in [400, 404, 405, 415, 422, 501] {
        assert_eq!(judged(status, "{}"), Outcome::NotSupported, "{status}");
    }
    assert_eq!(judged(500, r#"{"error":{"message":"tools param requires --jinja flag"}}"#), Outcome::NotSupported);
    assert_eq!(judged(500, r#"{"error":{"type":"not_supported_error"}}"#), Outcome::NotSupported);
    for status in [500, 502, 201, 204, 307] {
        assert_eq!(judged(status, "{}"), Outcome::DoesNotWork, "{status}");
    }
    for status in [401, 403, 429, 503] {
        assert_eq!(judged(status, "{}"), Outcome::NotTested, "{status}");
    }
    assert_eq!(judged(400, r#"{"error":{"type":"exceed_context_size_error"}}"#), Outcome::NotTested);
}

#[test]
fn a_missing_answer_is_never_does_not_work() {
    for why in [Lost::Gone { sent: true }, Lost::TimeLimit, Lost::Connection, Lost::TooLarge] {
        assert_eq!(lost(why).outcome, Outcome::NotTested, "{why:?}");
    }
}

#[test]
fn context_floor_64k_judges_loaded_context() {
    assert_eq!(CONTEXT_FLOOR_64K, 64_000);
    let usual = ", less than the 64,000 that coding agents usually want.";
    for (loaded, note) in [
        (131_072, "Context: 131,072 tokens.".to_string()),
        (64_000, "Context: 64,000 tokens.".to_string()),
        (63_999, format!("Context: 63,999 tokens{usual}")),
        (8_192, format!("Context: 8,192 tokens{usual}")),
        (512, format!("Context: 512 tokens{usual}")),
    ] {
        let v = judge_context_floor(Some(loaded));
        assert_eq!((v.outcome, v.note), (Outcome::Reported, note));
    }
    assert_eq!(judge_context_floor(None).outcome, Outcome::NotTested);
}

#[tokio::test]
async fn a_right_answer_to_every_request_works_and_only_fixed_text_is_sent() {
    let rig = Rig::started().await;
    let view = rig.view().await;
    assert_eq!(view["server"]["model_name"], "tiny-q4.gguf");
    let run = rig.checked().await;
    assert_eq!(run["state"], "done", "{run}");
    assert_eq!(run["standing"], "current");
    for (check, outcome) in outcomes(&run) {
        if check == "context_floor_64k" {
            // The stand-in server reports n_ctx: 4096 on /props.
            assert_eq!(outcome, "reported", "{check}: {run}");
        } else {
            assert_eq!(outcome, "works", "{check}: {run}");
        }
    }
    assert_eq!(one(&run, "embeddings")["note"], "A list of 3 numbers.");
    assert_eq!(one(&run, "pictures")["tries"], 1);
    let seen = rig.seen();
    assert_eq!(seen.len(), 9, "{seen:?}");
    let sent = ALL.into_iter().flat_map(|check| check.requests().into_iter().map(move |(_, body)| (check, body)));
    for (line, (check, body)) in seen.iter().zip(sent) {
        let parts: Vec<&str> = line.split('\t').collect();
        assert_eq!(parts[3], body);
        if check == Check::Pictures {
            assert!(parts[0].starts_with("picture_"), "{}", parts[0]);
        } else {
            assert_eq!(parts[0], check.id());
            assert!(!body.contains("image"), "{body}");
        }
        assert!(!body.contains("http"), "{body}");
    }
    rig.stop().await;
}

#[tokio::test]
async fn a_refused_and_a_wrong_answer_are_each_tried_twice() {
    let rig = Rig::started().await;
    rig.says("embeddings", "501\n{\"error\":{\"type\":\"not_supported_error\"}}");
    rig.says("json", "200\n{\"choices\":[{\"message\":{\"content\":\"{}\"}}]}");
    rig.says_once("plain", "200\nnonsense");
    let run = rig.checked().await;
    let brief = |check: &str| {
        let r = one(&run, check);
        (r["outcome"].as_str().unwrap().to_string(), r["tries"].as_u64().unwrap(), r["differed"].as_bool().unwrap())
    };
    assert_eq!(brief("embeddings"), ("not_supported".into(), 2, false));
    assert_eq!(brief("json"), ("does_not_work".into(), 2, false));
    assert_eq!(brief("plain"), ("works".into(), 2, true));
    assert_eq!(brief("one_tool"), ("works".into(), 1, false));
    assert_eq!(rig.seen().len(), 12);
    rig.stop().await;
}

#[tokio::test]
async fn silence_a_cut_stream_and_an_oversize_answer() {
    let limits = Limits { time: Duration::from_secs(5), answer: 4096, ..Limits::default() };
    let rig = Rig::with_limits(limits).await;
    rig.start(rig.request()).await;
    rig.says("plain", "silent");
    rig.says("stream", "cut 200\ndata: {}\n\n");
    rig.says("json", &format!("200\n{}", "x".repeat(5000)));
    // Half a body, and then nothing.
    rig.says("one_tool", "stall 200\n{\"choices\":[");
    let run = rig.checked().await;
    assert_eq!(one(&run, "plain")["outcome"], "not_tested");
    assert_eq!(one(&run, "plain")["note"], "No full answer within the time limit.");
    assert_eq!(one(&run, "plain")["tries"], 1);
    assert_eq!(one(&run, "stream")["outcome"], "not_tested");
    assert_eq!(one(&run, "stream")["note"], "The connection to the engine was lost.");
    assert_eq!(one(&run, "json")["outcome"], "not_tested");
    assert_eq!(one(&run, "json")["note"], "The answer was larger than TOOL reads.");
    assert_eq!(one(&run, "one_tool")["note"], "No full answer within the time limit.");
    assert_eq!(run["state"], "done");
    rig.stop().await;
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let elsewhere = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let to = format!("http://{}/v1/chat/completions", elsewhere.local_addr().unwrap());
    let rig = Rig::started().await;
    rig.says("plain", &format!("redirect {to}\n"));
    let run = rig.checked().await;
    assert_eq!(one(&run, "plain")["outcome"], "does_not_work", "{run}");
    let arrived = tokio::time::timeout(Duration::from_millis(200), elsewhere.accept()).await;
    assert!(arrived.is_err(), "a request followed the redirect");
    rig.stop().await;
}

#[tokio::test]
async fn a_server_that_ends_during_a_check_is_not_tested() {
    let rig = Rig::started().await;
    rig.says("json", "die");
    let run = rig.checked().await;
    assert_eq!(run["state"], "ended_early", "{run}");
    assert_eq!(one(&run, "plain")["outcome"], "works");
    assert_eq!(one(&run, "json")["outcome"], "not_tested");
    assert_eq!(one(&run, "json")["note"], "The server stopped during this check.");
    assert_eq!(one(&run, "limit")["note"], "The server stopped before this check.");
}

/// Far longer than a process needs to end, so these two do not depend on how
/// fast this computer is.
const LONG_SETTLE: Duration = Duration::from_secs(5);

#[tokio::test]
async fn a_5xx_from_a_server_going_down_is_not_tested() {
    let rig = Rig::settling(LONG_SETTLE).await;
    rig.says("json", "dying 500\n{}");
    let run = rig.checked().await;
    assert_eq!(run["state"], "ended_early", "{run}");
    assert_eq!(one(&run, "json")["outcome"], "not_tested");
    assert_eq!(one(&run, "json")["tries"], 1);
    assert_eq!(one(&run, "json")["note"], "The server stopped during this check.");
}

#[tokio::test]
async fn a_server_gone_at_the_second_try_after_a_5xx_is_not_tested() {
    let rig = Rig::settling(LONG_SETTLE).await;
    rig.says_once("json", "500\n{}");
    rig.says("json", "die");
    let run = rig.checked().await;
    assert_eq!(one(&run, "json")["outcome"], "not_tested", "{run}");
    assert_eq!(one(&run, "json")["tries"], 2);
    assert_eq!(run["state"], "ended_early");
}

/// Other contents under the same name.
fn change(model: &FsPath) {
    std::fs::write(model, build_test_gguf(Some("{{ messages }} and more"), &[])).unwrap();
}

#[tokio::test]
async fn a_file_changed_while_it_is_served_is_not_asked_about() {
    let rig = Rig::started().await;
    change(&rig.model);
    let (code, answer) = rig.press().await;
    assert_eq!(code, StatusCode::CONFLICT, "{answer}");
    // The reason the check itself gives.
    assert!(answer["error"].as_str().unwrap().starts_with("Refused: the local model file 'tiny-q4.gguf'"), "{answer}");
    assert!(rig.seen().is_empty());
    rig.stop().await;
}

#[tokio::test]
async fn a_file_changed_during_a_run_ends_it() {
    let limits = Limits { time: Duration::from_secs(5), answer: 4096, ..Limits::default() };
    let rig = Rig::with_limits(limits).await;
    rig.start(rig.request()).await;
    rig.says("plain", "silent");
    assert_eq!(rig.press().await.0, StatusCode::ACCEPTED);
    rig.until_asked(1).await;
    change(&rig.model);
    let run = rig.finished().await["runs"][0].clone();
    assert_eq!(run["state"], "ended_early", "{run}");
    assert_eq!(one(&run, "stream")["outcome"], "not_tested");
    assert_eq!(one(&run, "stream")["tries"], 0);
    for check in ["stream", "embeddings", "pictures"] {
        assert_eq!(one(&run, check)["note"], "TOOL's check before sending refused this model, so nothing was sent.");
    }
    assert_eq!(rig.seen().len(), 1);
    rig.stop().await;
}

#[tokio::test]
async fn older_results_are_counted_and_move_up_when_one_is_deleted() {
    let rig = Rig::started().await;
    let server = crate::engine_host::ask::server(&rig.host).unwrap();
    for n in 0..51 {
        store::begin(&rig.state.db, &format!("r{n}"), &server).unwrap();
    }
    let view = rig.view().await;
    assert_eq!((view["runs"].as_array().unwrap().len(), view["more"].as_u64()), (50, Some(1)));
    let (_, after) = call(&rig.app, "DELETE", "/engine-check/r50", ROOT, None).await;
    assert_eq!((after["runs"].as_array().unwrap().len(), after["more"].as_u64()), (50, Some(0)));
    rig.stop().await;
}

#[tokio::test]
async fn a_server_replaced_meanwhile_ends_the_run_and_is_asked_nothing() {
    let rig = Rig::started().await;
    rig.says("plain", "silent");
    assert_eq!(rig.press().await.0, StatusCode::ACCEPTED);
    rig.until_asked(1).await;
    rig.restart_as_new().await;
    let run = rig.finished().await["runs"][0].clone();
    assert_eq!(run["state"], "ended_early", "{run}");
    assert_eq!(one(&run, "plain")["outcome"], "not_tested");
    assert_eq!(rig.seen().len(), 1);
    rig.stop().await;
}

#[tokio::test]
async fn cancel_ends_the_run_and_a_second_start_waits_for_it() {
    let rig = Rig::started().await;
    rig.says("stream", "silent");
    let (code, started) = rig.press().await;
    assert_eq!(code, StatusCode::ACCEPTED);
    let id = started["running"].as_str().unwrap().to_string();
    rig.until_asked(2).await;

    let (code, second) = rig.press().await;
    assert_eq!((code, second["error"].as_str()), (StatusCode::CONFLICT, Some(RUNNING)), "{second}");
    let (code, _) = call(&rig.app, "DELETE", &format!("/engine-check/{id}"), ROOT, None).await;
    assert_eq!(code, StatusCode::CONFLICT);

    let (code, _) = call(&rig.app, "POST", "/engine-check/cancel", ROOT, None).await;
    assert_eq!(code, StatusCode::OK);
    let run = rig.finished().await["runs"][0].clone();
    assert_eq!(run["state"], "cancelled", "{run}");
    assert_eq!(one(&run, "plain")["outcome"], "works");
    assert_eq!(one(&run, "stream")["outcome"], "not_tested");
    assert_eq!(one(&run, "json")["note"], "Cancelled before this check.");
    assert_eq!(rig.seen().len(), 2);

    let (code, after) = call(&rig.app, "DELETE", &format!("/engine-check/{id}"), ROOT, None).await;
    assert_eq!(code, StatusCode::OK);
    assert_eq!(after["runs"], json!([]));
    let (code, _) = call(&rig.app, "DELETE", &format!("/engine-check/{id}"), ROOT, None).await;
    assert_eq!(code, StatusCode::NOT_FOUND);
    rig.stop().await;
}

#[tokio::test]
async fn a_run_cut_off_by_a_gateway_restart_shows_as_ended_early() {
    let rig = Rig::started().await;
    rig.says("plain", "silent");
    assert_eq!(rig.press().await.0, StatusCode::ACCEPTED);
    // A gateway that started again has the rows and no run.
    let again = Checker { slot: Slot::default(), ..rig.checker.clone() };
    let (_, view) = call(&app_for(&rig.state, again), "GET", "/engine-check", ROOT, None).await;
    assert!(view["running"].is_null());
    assert_eq!(view["runs"][0]["state"], "ended_early", "{view}");
    call(&rig.app, "POST", "/engine-check/cancel", ROOT, None).await;
    rig.finished().await;
    rig.stop().await;
}

#[tokio::test]
async fn a_start_needs_a_ready_server_the_seen_file_and_known_fields() {
    let rig = Rig::with_limits(Limits::default()).await;
    let start = |body: &'static str| call(&rig.app, "POST", "/engine-check", ROOT, Some(body));
    assert!(rig.view().await["server"].is_null());
    let (code, answer) = start(r#"{"sha256":"abc"}"#).await;
    assert_eq!((code, answer["error"].as_str()), (StatusCode::CONFLICT, Some(NO_SERVER)));
    rig.start(rig.request()).await;
    let (code, answer) = start(r#"{"sha256":"abc"}"#).await;
    assert_eq!((code, answer["error"].as_str()), (StatusCode::CONFLICT, Some(OTHER_FILE)));
    for body in ["{}", r#"{"sha256":"abc","prompt":"mine"}"#, r#"{"sha256":7}"#, "not json"] {
        let (code, answer) = start(body).await;
        assert_eq!((code, answer["error"].as_str()), (StatusCode::BAD_REQUEST, Some(UNREADABLE)), "{body}");
    }
    assert!(rig.seen().is_empty());
    rig.stop().await;
}

#[tokio::test]
async fn a_result_is_current_only_for_the_same_file_program_and_settings() {
    let rig = Rig::started().await;
    rig.checked().await;
    let standing = || async { rig.view().await["runs"][0]["standing"].as_str().unwrap().to_string() };
    assert_eq!(standing().await, "current");
    rig.restart_as_new().await;
    assert_eq!(standing().await, "current");

    rig.stop().await;
    assert_eq!(standing().await, "no_server");
    rig.start(StartRequest { context: Some(2048), ..rig.request() }).await;
    assert_eq!(standing().await, "other_settings");

    rig.stop().await;
    let program = rig.second_bin.join(program_name()).to_string_lossy().into_owned();
    rig.start(StartRequest { program, ..rig.request() }).await;
    assert_eq!(standing().await, "other_program");

    rig.stop().await;
    std::fs::write(&rig.model, build_test_gguf(Some("{{ messages }} "), &[])).unwrap();
    model_integrity::observe(&rig.state.db, &rig.model).unwrap();
    model_integrity::accept_current(&rig.state.db, &rig.model).unwrap();
    rig.start(rig.request()).await;
    assert_eq!(standing().await, "other_file");
    rig.stop().await;
}

#[tokio::test]
async fn no_key_and_no_text_of_the_model_is_kept_shown_or_logged() {
    let logged = crate::trace_log::capture::capture();

    let rig = Rig::started().await;
    rig.says("plain", "500\n{\"error\":{\"message\":\"ZEBRAWORDS failed\"}}");
    rig.says("json", "200\n{\"choices\":[{\"message\":{\"content\":\"ZEBRAWORDS\"}}]}");
    rig.checked().await;
    let key = rig.seen()[0].split('\t').nth(2).unwrap().strip_prefix("Bearer ").unwrap().to_string();
    assert!(key.len() > 30);

    let view = rig.view().await.to_string();
    let rows: String = store::list(&rig.state.db)
        .unwrap()
        .iter()
        .map(|r| format!("{r:?}"))
        .collect();
    let audit = serde_json::to_string(&rig.state.db.list_audit_log().unwrap()).unwrap();
    let log = logged.text();
    assert!(audit.contains("engine_check"), "{audit}");
    assert!(log.contains("connecting to 127.0.0.1"), "the calls to the engine were not logged: {log}");
    for (place, text) in [("answer", &view), ("rows", &rows), ("audit", &audit), ("log", &log)] {
        assert!(!text.contains(&key), "the key is in the {place}");
        assert!(!text.contains("ZEBRAWORDS"), "text of the model is in the {place}: {text}");
    }
    rig.stop().await;
}

#[tokio::test]
async fn only_the_owner_can_use_the_routes() {
    let dir = crate::test_folders::Folder::from(tempfile::tempdir().unwrap());
    let state = app_state(dir.path());
    let app = crate::api::build_router(state.clone());
    assert_eq!(call(&app, "GET", "/api/engine-check", ROOT, None).await.0, StatusCode::OK);

    let session = r#"{"session_id":"s1","agent_id":"a1"}"#;
    let (code, agent) = call(&app, "POST", "/api/principals/agents", ROOT, Some(session)).await;
    assert!(code.is_success(), "{agent}");
    let device = r#"{"name":"phone","scopes":["read_approvals"]}"#;
    let (code, phone) = call(&app, "POST", "/api/principals/devices", ROOT, Some(device)).await;
    assert!(code.is_success(), "{phone}");

    let routes = [("GET", "/engine-check"), ("POST", "/engine-check"), ("POST", "/engine-check/cancel"), ("DELETE", "/engine-check/x")];
    let body = |method: &str, path: &str| (method == "POST" && path == "/engine-check").then_some(r#"{"sha256":"a"}"#);
    for (method, path) in routes {
        let (code, _) = call(&app, method, &format!("/api{path}"), "not-a-token", None).await;
        assert_eq!(code, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    for token in [agent["token"].as_str().unwrap(), phone["token"].as_str().unwrap()] {
        let caller = crate::principal::resolve(&state.db, ROOT, token).unwrap();
        // The handlers refuse on their own too, without the middleware.
        let bare = routes_with(Checker::default()).layer(Extension(caller)).with_state(state.clone());
        for (method, path) in routes {
            let (code, _) = call(&app, method, &format!("/api{path}"), token, body(method, path)).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "{method} {path}");
            let (code, _) = call(&bare, method, path, token, body(method, path)).await;
            assert_eq!(code, StatusCode::FORBIDDEN, "handler {method} {path}");
        }
    }
}
