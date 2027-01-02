//! Eval arena tests (#42). The model is a loopback HTTP server reached
//! through the normal provider paths, so spend, privacy and integrity gates
//! really run. Nothing leaves the computer and coding replies are judged by a
//! fake verifier, so results do not depend on Python or a sandbox.

use super::grade::{grade, Outcome};
use super::plan::{self, RunRequest, BUILTIN_REFUSAL};
use super::runner;
use super::stats;
use super::store;
use super::tasks::{self, Grader, Task};
use super::{CodeVerdict, Verifier};
use crate::api::AppState;
use crate::db::Database;
use crate::principal::Principal;
use crate::providers::SecretVault;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::Semaphore;
use tower::ServiceExt;

const ROOT: &str = "rootEVALtoken0123456789abcdef0123456789ab";

struct Env {
    db: Database,
    vault: SecretVault,
    state: AppState,
    app: Router,
    dir: tempfile::TempDir,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
    vault.set_key("openai", "sk-test-not-real".into());
    vault.set_key("openai_compat", "sk-test-not-real".into());
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        vault: vault.clone(),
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
    Env { dir, db: state.db.clone(), vault, app: crate::api::build_router(state.clone()), state }
}

async fn call(app: &Router, method: &str, uri: &str, token: &str, body: Option<Value>) -> (StatusCode, Value) {
    let b = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:7700")
        .header("authorization", format!("Bearer {}", token));
    let req = match body {
        Some(v) => b.header("content-type", "application/json").body(Body::from(v.to_string())).unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).to_string();
    (status, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

// ---------------------------------------------------------------------------
// The fake model
// ---------------------------------------------------------------------------

struct Reply {
    status: u16,
    content: String,
    /// (prompt, completion, cached) tokens; `None` reports no usage.
    usage: Option<(i64, i64, Option<i64>)>,
}

fn ok(content: impl Into<String>) -> Reply {
    Reply { status: 200, content: content.into(), usage: Some((100, 10, None)) }
}

type Responder = Arc<dyn Fn(&Value) -> Reply + Send + Sync>;

#[derive(Clone)]
struct Mock {
    url: String,
    bodies: Arc<Mutex<Vec<Value>>>,
    /// One permit per answered request.
    gate: Arc<Semaphore>,
}

impl Mock {
    fn hits(&self) -> usize {
        self.bodies.lock().unwrap().len()
    }
}

const OPEN: usize = 1_000_000;

async fn mock(permits: usize, respond: Responder) -> Mock {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let m = Mock { url, bodies: Arc::default(), gate: Arc::new(Semaphore::new(permits)) };
    let (bodies, gate) = (m.bodies.clone(), m.gate.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let (bodies, gate, respond) = (bodies.clone(), gate.clone(), respond.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let body = loop {
                    let n = sock.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") else { continue };
                    let head = String::from_utf8_lossy(&buf[..split]).to_ascii_lowercase();
                    let len = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                        .unwrap_or(0);
                    if buf.len() >= split + 4 + len {
                        break serde_json::from_slice::<Value>(&buf[split + 4..split + 4 + len]).unwrap_or(Value::Null);
                    }
                };
                bodies.lock().unwrap().push(body.clone());
                gate.acquire().await.unwrap().forget();
                let r = respond(&body);
                let mut out = json!({ "choices": [ { "message": { "role": "assistant", "content": r.content } } ] });
                // A model asked for under this kind of name answers as another.
                if let Some(asked) = body["model"].as_str().filter(|m| m.ends_with("-renamed")) {
                    out["model"] = json!(format!("{asked}-mini"));
                }
                if let Some((input, output, cached)) = r.usage {
                    out["usage"] = json!({ "prompt_tokens": input, "completion_tokens": output });
                    if let Some(c) = cached {
                        out["usage"]["prompt_tokens_details"] = json!({ "cached_tokens": c });
                    }
                }
                if r.status != 200 {
                    let why = if r.content.is_empty() { "boom" } else { r.content.as_str() };
                    out = json!({ "error": { "message": why } });
                }
                let out = out.to_string();
                let resp = format!(
                    "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    r.status,
                    out.len(),
                    out
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    m
}

fn last_message(body: &Value) -> &str {
    body["messages"].as_array().and_then(|m| m.last()).and_then(|m| m["content"].as_str()).unwrap_or("")
}

fn task_of(body: &Value) -> Task {
    let text = last_message(body);
    tasks::tasks().into_iter().find(|t| text.contains(&t.prompt)).expect("a task prompt")
}

/// A correct reply for each task.
fn right(t: &Task) -> String {
    match t.grader {
        Grader::Json(v) => v.to_string(),
        Grader::Final(v) => format!("Working it out.\nFINAL: {v}"),
        Grader::Exact(v) => v.to_string(),
        Grader::Evidence { answer, source, .. } => {
            let quote = match t.id {
                "ev-01" => "From that date the building closes at 6 pm on weekdays.",
                "ev-02" => "The status light blinks amber when power is low.",
                "ev-03" => "It found errors in 17 of them",
                _ => "Hotfixes may go out on any day but need two approvals.",
            };
            assert!(source.contains(quote));
            json!({ "answer": answer, "evidence": quote }).to_string()
        }
        Grader::Tool { tool, args } => format!(r#"{{"tool":"{tool}","arguments":{args}}}"#),
        Grader::Code { .. } => "```python\ndef f():\n    pass  # good\n```".into(),
    }
}

/// Well formed and wrong.
fn wrong(t: &Task) -> String {
    match t.grader {
        Grader::Json(_) => r#"{"nope":1}"#.into(),
        Grader::Final(_) => "FINAL: 999999".into(),
        Grader::Exact(_) => "something else".into(),
        Grader::Evidence { source, .. } => {
            json!({ "answer": "999999", "evidence": source.split('.').next().unwrap() }).to_string()
        }
        Grader::Tool { .. } => r#"{"tool":"read","arguments":{"path":"nope.txt"}}"#.into(),
        Grader::Code { .. } => "```python\ndef f():\n    pass\n```".into(),
    }
}

fn verifier() -> Verifier {
    Arc::new(|code: String, _tests: String| {
        Box::pin(async move {
            if code.contains("# unverifiable") {
                CodeVerdict::NotVerified
            } else if code.contains("# good") {
                CodeVerdict::Passed
            } else {
                CodeVerdict::Failed
            }
        })
    })
}

/// A request for a llama.cpp engine at the fake server, comparing
/// temperature, one trial.
fn local(m: &Mock) -> Value {
    json!({ "provider": "llamacpp", "model_id": "fake-model", "endpoint": m.url,
            "a": {}, "b": { "temperature": 0.9 }, "trials": 1 })
}

fn build(e: &Env, req: &Value) -> Result<plan::Plan, plan::Refused> {
    plan::build(&e.db, &e.vault, &serde_json::from_value::<RunRequest>(req.clone()).expect("request shape"))
}

async fn start(e: &Env, req: &Value) -> (String, tokio::task::JoinHandle<()>) {
    let plan = build(e, req).unwrap_or_else(|r| panic!("refused: {}", r.1));
    runner::launch(&e.db, &e.vault, plan, "owner", verifier()).unwrap()
}

async fn finished(e: &Env, req: &Value) -> Value {
    let (id, job) = start(e, req).await;
    job.await.unwrap();
    detail(e, &id).await
}

async fn detail(e: &Env, id: &str) -> Value {
    let (st, v) = call(&e.app, "GET", &format!("/api/benchmark/runs/{id}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

async fn until(what: &str, mut f: impl FnMut() -> bool) {
    for _ in 0..600 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("timed out waiting for {what}");
}

fn arm<'a>(run: &'a Value, i: usize) -> &'a Value {
    &run["results"]["arms"][i]
}

// ---------------------------------------------------------------------------
// The task set and graders
// ---------------------------------------------------------------------------

#[test]
fn the_task_set_is_large_enough_and_locked() {
    let all = tasks::tasks();
    assert!(all.len() >= 20, "{}", all.len());
    for category in ["extraction", "reasoning", "format", "evidence", "tool_call", "code"] {
        assert!(all.iter().filter(|t| t.category == category).count() >= 3, "{category}");
    }
    let mut ids: Vec<&str> = all.iter().map(|t| t.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), all.len(), "task ids must be unique");
    // Changing a prompt, an expected answer or a grader needs a new
    // SUITE_VERSION (or GRADER_VERSION) and then a new pin here.
    assert_eq!(
        (tasks::SUITE_VERSION, tasks::GRADER_VERSION, tasks::suite_hash().as_str()),
        (1, 3, SUITE_PIN)
    );
    let mut changed = tasks::tasks();
    changed[0].grader = Grader::Json("{}");
    assert_ne!(tasks::hash_tasks(1, 3, &changed), SUITE_PIN);
}

const SUITE_PIN: &str = "ee901331b4e4f024ab3951d328b0ef41338baf2f097721c68673beff15508b12";

#[test]
fn prompts_never_carry_the_expected_reply() {
    for t in tasks::tasks() {
        // Answers that are data in a source text are allowed there; the
        // expected reply itself never is.
        assert!(!t.prompt.contains(&right(&t)), "{}", t.id);
        match t.grader {
            Grader::Json(v) => assert!(!t.prompt.contains(v), "{}", t.id),
            Grader::Exact(v) => assert!(!t.prompt.contains(v), "{}", t.id),
            Grader::Final(v) => assert!(!t.prompt.contains(&format!("FINAL: {v}")), "{}", t.id),
            Grader::Tool { args, .. } => assert!(!t.prompt.contains(args), "{}", t.id),
            Grader::Code { tests } => assert!(tests.lines().all(|l| !t.prompt.contains(l)), "{}", t.id),
            Grader::Evidence { .. } => {}
        }
    }
}

#[tokio::test]
async fn only_the_right_reply_passes() {
    let v = verifier();
    for t in tasks::tasks() {
        let passes = |reply: String| {
            let (v, g) = (v.clone(), t.grader);
            async move { grade(&g, &reply, &v).await.outcome == Outcome::Passed }
        };
        assert!(passes(right(&t)).await, "{}: the right reply", t.id);
        let near: Vec<String> = match t.grader {
            Grader::Json(x) => vec![
                format!("Here you go: {x}"),
                format!("{x}\n{x}"),
                format!("[{x}]"),
                x.replacen('{', r#"{"extra":1,"#, 1),
                // A number sent as text, or a changed letter.
                x.replace("194.4", "\"194.4\"").replace("4418", "\"4418\"").replace("B214", "B215")
                    .replace("false", "\"false\"").replace(":3", ":\"3\""),
            ],
            Grader::Final(x) => vec![
                x.to_string(),
                format!("FINAL: {x}0"),
                format!("FINAL: {x}."),
                format!("FINAL: {x}\nOr maybe not."),
                format!("FINAL: 1\nFINAL: {x}"),
                format!("FINAL: yes, no, 13, 135, 90, Cole, 75, {x}"),
            ],
            Grader::Exact(x) => vec![format!("{x}!"), format!("Sure:\n{x}"), x.to_uppercase() + "x", format!("{x}\n{x}")],
            Grader::Evidence { answer, source, .. } => vec![
                // Right answer, invented quote.
                json!({ "answer": answer, "evidence": "The manual clearly states this value." }).to_string(),
                // Right answer, trivial quote.
                json!({ "answer": answer, "evidence": source.split_whitespace().next().unwrap() }).to_string(),
                json!({ "answer": answer }).to_string(),
                json!({ "answer": [answer], "evidence": source }).to_string(),
                json!({ "answer": format!("{answer} or 5"), "evidence": source }).to_string(),
            ],
            Grader::Tool { tool, args } => vec![
                format!("[{}]", right(&t)),
                format!(r#"{{"tool":"write","arguments":{{"path":"a","content":"b"}}}}"#),
                format!(r#"{{"tool":"{tool}","arguments":{}}}"#, args.replacen('}', r#","x":1}"#, 1)),
                format!(r#"{{"tool":"{tool}","arguments":{{}}}}"#),
                wrong(&t),
            ],
            Grader::Code { .. } => vec![
                wrong(&t),
                "def f():\n    pass  # good".into(),
                format!("{}\n{}", right(&t), right(&t)),
            ],
        };
        for reply in near {
            assert!(!passes(reply.clone()).await, "{}: near miss passed: {reply}", t.id);
        }
        for reply in [String::new(), "   \n".into(), t.prompt.clone(), "return local def".into(), wrong(&t)] {
            assert!(!passes(reply.clone()).await, "{}: passed: {reply}", t.id);
        }
    }
}

#[tokio::test]
async fn evidence_and_tool_failures_say_why() {
    let v = verifier();
    let all = tasks::tasks();
    let ev = all.iter().find(|t| t.id == "ev-02").unwrap();
    let invented = json!({ "answer": "amber", "evidence": "The light is amber when the cells are flat." }).to_string();
    let g = grade(&ev.grader, &invented, &v).await;
    assert_eq!(g.outcome, Outcome::Failed);
    assert!(g.reason.contains("quote"), "{}", g.reason);
    let tool = all.iter().find(|t| t.id == "tc-01").unwrap();
    assert!(grade(&tool.grader, "read docs/setup.md", &v).await.malformed);
    assert!(grade(&tool.grader, r#"{"tool":"delete_all","arguments":{}}"#, &v).await.malformed);
    let other = grade(&tool.grader, r#"{"tool":"bash","arguments":{"command":"cat docs/setup.md"}}"#, &v).await;
    assert!(!other.malformed && other.outcome == Outcome::Failed);
    let code = all.iter().find(|t| t.id == "cd-01").unwrap();
    let g = grade(&code.grader, "```python\n# unverifiable\n```", &v).await;
    assert_eq!(g.outcome, Outcome::NotGraded);
    // No reason holds an expected answer.
    for t in &all {
        let g = grade(&t.grader, &wrong(t), &v).await;
        assert!(!g.reason.contains(&right(t)), "{}", g.reason);
    }
}

#[test]
fn voting_compares_parsed_answers_not_text() {
    let t = tasks::tasks().into_iter().find(|t| t.id == "rs-01").unwrap();
    let samples = vec!["long text a\nFINAL: 12".to_string(), "b\nFINAL: 13".into(), "c\nFINAL: 13".into()];
    assert_eq!(runner::vote(&t, samples), "b\nFINAL: 13");
}

#[test]
fn bootstrap_is_reproducible() {
    let d = [1.0, 0.0, 0.0, -1.0, 1.0, 1.0, 0.0, 0.5];
    assert_eq!(stats::bootstrap(&d, 42), stats::bootstrap(&d, 42));
    let (lo, hi) = stats::bootstrap(&d, 42);
    assert!(lo <= 0.3125 && 0.3125 <= hi && lo < hi);
    assert_eq!(stats::bootstrap(&[1.0; 8], 42), (1.0, 1.0));
    assert_eq!(stats::bootstrap(&[0.0; 8], 42), (0.0, 0.0));
}

// ---------------------------------------------------------------------------
// Runs
// ---------------------------------------------------------------------------

/// Arm A (temperature 0.2) misses the reasoning tasks, errors on fm-04 and
/// replies with unrunnable code on cd-03. Arm B is right everywhere.
fn numbers_responder() -> Responder {
    Arc::new(|body: &Value| {
        let t = task_of(body);
        let b = body["temperature"].as_f64().unwrap() > 0.5;
        if t.id == "cd-03" {
            return ok("```python\n# unverifiable\n```");
        }
        if !b && t.id == "fm-04" {
            return Reply { status: 500, content: String::new(), usage: None };
        }
        let text = if !b && t.category == "reasoning" { wrong(&t) } else { right(&t) };
        let mut r = ok(text);
        if !b {
            r.usage = Some((100, 10, Some(40)));
        }
        r
    })
}

#[tokio::test]
async fn a_full_run_with_known_replies_gives_exactly_these_numbers() {
    let e = env();
    let m = mock(OPEN, numbers_responder()).await;
    let model = "evaltest-numbers";
    crate::providers::set_test_base_url(model, Some(m.url.clone()));
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m: 10.0,
            output_per_m: 100.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
    let req = json!({ "provider": "openai", "model_id": model, "privacy_class": "api_ok",
                      "a": {}, "b": { "temperature": 0.9 }, "trials": 2, "budget_usd": 50.0 });
    let (st, est) = call(&e.app, "POST", "/api/benchmark/estimate", ROOT, Some(req.clone())).await;
    assert_eq!(st, StatusCode::OK, "{est}");
    assert_eq!(est["max_calls"], 100);
    assert!(est["max_usd"].as_f64().unwrap() > 0.0, "{est}");
    assert_eq!(m.hits(), 0, "an estimate calls nothing");

    let run = finished(&e, &req).await;
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(m.hits(), 100);
    let (a, b) = (arm(&run, 0), arm(&run, 1));
    // 25 tasks, 2 trials: A fails 6 reasoning tasks, errors on 1, cannot run 1.
    for (got, want) in [(a, [34, 46, 2, 2]), (b, [48, 48, 2, 0])] {
        let seen = [&got["solved"], &got["graded"], &got["not_graded"], &got["errors"]].map(|v| v.as_i64().unwrap());
        assert_eq!(seen, want, "{got}");
        assert_eq!(got["trials"], 50);
    }
    assert_eq!(a["solve_rate"].as_f64().unwrap(), 34.0 / 46.0);
    assert_eq!(b["solve_rate"].as_f64().unwrap(), 1.0);
    // B: every call reported 100 in and 10 out.
    assert_eq!(b["total_tokens"], 50 * 110);
    assert_eq!(b["tokens_per_task"].as_f64().unwrap(), 110.0);
    // A: 48 answered calls, plus the 2 errored ones at their upper bound.
    assert!(a["total_tokens"].as_i64().unwrap() > 48 * 110 + 2 * 1024, "{a}");
    assert_eq!(a["usage_not_reported"], 2);
    assert_eq!((a["upper_bound"].as_bool(), b["upper_bound"].as_bool()), (Some(true), Some(false)));
    let note = run["results"]["cost_note"].as_str().unwrap();
    assert!(note.contains("upper bounds") && note.contains("only from those bounds"), "{note}");
    // $0.002 per answered call; errored calls keep their reservation.
    let total_a = a["total_cost_usd"].as_f64().unwrap();
    let total_b = b["total_cost_usd"].as_f64().unwrap();
    assert!((total_b - 0.1).abs() < 1e-9, "{total_b}");
    assert!(total_a > 48.0 * 0.002 + 2.0 * 0.1, "errored trials are costed: {total_a}");
    assert!((a["cost_per_solved_usd"].as_f64().unwrap() - total_a / 34.0).abs() < 1e-12);
    assert!((b["cost_per_solved_usd"].as_f64().unwrap() - total_b / 48.0).abs() < 1e-12);
    assert_eq!(a["cache_hit_rate"].as_f64().unwrap(), 0.4);
    assert!(b["cache_hit_rate"].is_null(), "not reported is not 0: {b}");

    let c = &run["results"]["comparison"];
    // fm-04 (errored in A) and cd-03 (not run) are not compared.
    assert_eq!(c["tasks"], 23, "{c}");
    assert_eq!(c["difference"].as_f64().unwrap(), 6.0 / 23.0);
    assert_eq!((c["fail_to_pass"].as_i64(), c["pass_to_fail"].as_i64()), (Some(6), Some(0)));
    assert_eq!(c["verdict"], "b", "{c}");
    let sentence = c["sentence"].as_str().unwrap();
    assert!(sentence.contains("23 tasks, up to 2 trials each") && sentence.contains("2 trials ended in an error"), "{sentence}");
    assert!(run["results"]["skill_overhead_tokens"].is_null());
    assert_eq!(run["provenance"]["endpoint_kind"], "third_party");
    assert_eq!(run["provenance"]["suite_hash"], SUITE_PIN);
    let shown = run.to_string();
    assert!(!shown.contains("sk-test-not-real") && !shown.contains(&m.url), "no key or address is stored");
    crate::providers::set_test_base_url(model, None);
}

#[tokio::test]
async fn an_echo_or_filler_model_solves_nothing() {
    for filler in [false, true] {
        let e = env();
        let respond: Responder = Arc::new(move |body: &Value| {
            ok(if filler { "return local def".to_string() } else { last_message(body).to_string() })
        });
        let m = mock(OPEN, respond).await;
        let run = finished(&e, &local(&m)).await;
        assert_eq!(run["status"], "done", "{run}");
        for i in 0..2 {
            assert_eq!(arm(&run, i)["solved"], 0, "{}", arm(&run, i));
            assert!(arm(&run, i)["cost_per_solved_usd"].is_null(), "none solved, no division");
            assert_eq!(arm(&run, i)["total_cost_usd"].as_f64(), Some(0.0));
        }
        assert_eq!(run["results"]["comparison"]["verdict"], "unclear");
        assert!(run["results"]["comparison"]["sentence"].as_str().unwrap().starts_with("No clear difference"));
    }
}

#[tokio::test]
async fn built_in_labels_are_refused_as_not_a_model() {
    let e = env();
    for provider in ["local_builtin", "mlx", "echo", ""] {
        let req = json!({ "provider": provider, "model_id": "qwen3-4b-local", "a": {}, "b": { "strategy": "vote" } });
        for route in ["estimate", "run"] {
            let (st, v) = call(&e.app, "POST", &format!("/api/benchmark/{route}"), ROOT, Some(req.clone())).await;
            assert_eq!((st, v["error"].as_str()), (StatusCode::BAD_REQUEST, Some(BUILTIN_REFUSAL)), "{provider}");
        }
    }
    assert!(store::list_runs(&e.db).unwrap().is_empty());
}

#[tokio::test]
async fn arm_b_changes_exactly_one_setting() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| ok("x"))).await;
    let with = |a: Value, b: Value| {
        let mut r = local(&m);
        r["a"] = a;
        r["b"] = b;
        r
    };
    for (a, b, needle) in [
        (json!({}), json!({ "strategy": "vote", "temperature": 0.9 }), "only one setting"),
        (json!({ "temperature": 0.5 }), json!({ "strategy": "vote" }), "only one setting"),
        (json!({}), json!({}), "same as arm A"),
        (json!({}), json!({ "max_tokens": 100 }), "512"),
        (json!({}), json!({ "temperature": 3.0 }), "0 to 2"),
        (json!({}), json!({ "strategy": "swarm" }), "Strategy"),
        (json!({ "skill": "x" }), json!({ "skill": "y" }), "switched off"),
    ] {
        let err = build(&e, &with(a.clone(), b.clone())).unwrap_err().1;
        assert!(err.contains(needle), "{a} {b}: {err}");
    }
    // A second model, or any unknown setting, cannot be smuggled in.
    for b in [json!({ "strategy": "vote", "model_id": "other" }), json!({ "provider": "openai" })] {
        let (st, _) = call(&e.app, "POST", "/api/benchmark/run", ROOT, Some(with(json!({}), b))).await;
        assert_eq!(st, StatusCode::UNPROCESSABLE_ENTITY);
    }
    let claude = json!({ "provider": "claude", "model_id": "claude-x", "privacy_class": "api_ok",
                         "a": {}, "b": { "temperature": 0.9 } });
    e.vault.set_key("claude", "sk-test-not-real".into());
    assert!(build(&e, &claude).unwrap_err().1.contains("temperature"));
    let mut huge = local(&m);
    huge["token_cap"] = json!(10_000_000);
    assert_eq!(build(&e, &huge).unwrap().token_cap, plan::MAX_TOKEN_CAP, "a caller cannot raise the cap");
    for trials in [0, 6] {
        let mut r = local(&m);
        r["trials"] = json!(trials);
        assert!(build(&e, &r).is_err());
    }
    let mut r = local(&m);
    r.as_object_mut().unwrap().remove("trials");
    assert_eq!(build(&e, &r).unwrap().trials, 3);
    assert_eq!(m.hits(), 0);
}

#[tokio::test]
async fn a_run_compares_the_model_with_and_without_tools_prompt() {
    let e = env();
    let m = mock(OPEN, Arc::new(|b: &Value| ok(right(&task_of(b))))).await;
    let mut req = local(&m);
    req["a"] = json!({ "tool_prompt": "maybe" });
    assert!(build(&e, &req).unwrap_err().1.contains("on or off"));
    req["a"] = json!({ "tool_prompt": "off" });
    req["b"] = json!({ "tool_prompt": "on" });
    let run = finished(&e, &req).await;
    assert_eq!((&run["status"], &run["changed"]), (&json!("done"), &json!("tool_prompt")), "{run}");
    let arms = &run["provenance"]["arms"];
    assert_eq!((&arms[0]["settings"]["tool_prompt"], &arms[1]["settings"]["tool_prompt"]), (&json!("off"), &json!("on")));

    // Half of the calls carried TOOL's prompt; the others no system message.
    let prompt = crate::providers::explanation_system_prompt("Eval");
    let bodies = m.bodies.lock().unwrap().clone();
    let systems: Vec<&Value> = bodies
        .iter()
        .flat_map(|b| b["messages"].as_array().unwrap())
        .filter(|x| x["role"] == "system")
        .collect();
    assert_eq!((bodies.len(), systems.len()), (50, 25));
    assert!(systems.iter().all(|x| x["content"] == prompt));

    let uri = format!("/api/benchmark/runs/{}/ab-efficiency?claimed_savings_pct=50", run["id"].as_str().unwrap());
    let (st, v) = call(&e.app, "GET", &uri, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!((&v["matched_tasks"], &v["left_out_tasks"]), (&json!(25), &json!(0)), "{v}");
    assert_ne!(v["verdict"], "cant_compare", "{v}");
}

#[tokio::test]
async fn all_four_strategies_run_for_real() {
    // Replaces the Phase 2 acceptance test, which checked the built-in echo.
    for (strategy, calls_b) in [("vote", 3), ("debate", 3), ("cascade", 1)] {
        let e = env();
        let m = mock(OPEN, Arc::new(|b: &Value| ok(right(&task_of(b))))).await;
        let mut req = local(&m);
        req["b"] = json!({ "strategy": strategy });
        let run = finished(&e, &req).await;
        assert_eq!(run["status"], "done", "{run}");
        assert_eq!(m.hits(), 25 * (1 + calls_b), "{strategy}");
        assert_eq!(arm(&run, 1)["solved"], 25, "{strategy}: {}", arm(&run, 1));
        assert_eq!(arm(&run, 1)["total_tokens"], 25 * calls_b * 110);
    }
}

#[tokio::test]
async fn cascade_retries_on_a_visible_fault_only_never_on_a_wrong_answer() {
    let cascade = |m: &Mock| {
        let mut r = local(m);
        r["b"] = json!({ "strategy": "cascade" });
        r
    };
    let e = env();
    let m = mock(OPEN, Arc::new(|b: &Value| ok(wrong(&task_of(b))))).await;
    let run = finished(&e, &cascade(&m)).await;
    assert_eq!(arm(&run, 1)["solved"], 0);
    assert_eq!(m.hits(), 50, "a well-formed wrong answer gets no second try");

    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| ok(""))).await;
    let run = finished(&e, &cascade(&m)).await;
    assert_eq!(run["status"], "done", "{run}");
    assert_eq!(m.hits(), 25 + 50, "an unreadable reply is tried once more");
}

#[tokio::test]
async fn unreported_usage_counts_as_an_upper_bound() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| Reply { status: 200, content: "x".into(), usage: None })).await;
    let run = finished(&e, &local(&m)).await;
    let a = arm(&run, 0);
    assert_eq!(a["usage_not_reported"], 25);
    assert!(a["total_tokens"].as_i64().unwrap() > 25 * 1024, "{a}");
    assert!(a["cache_hit_rate"].is_null());
}

#[tokio::test]
async fn the_token_cap_stops_before_the_call_that_could_pass_it() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| Reply { status: 200, content: "x".into(), usage: Some((1000, 1000, None)) })).await;
    let mut req = local(&m);
    req["token_cap"] = json!(5000);
    let run = finished(&e, &req).await;
    assert_eq!(run["status"], "stopped_token_limit", "{run}");
    assert_eq!(m.hits(), 2, "4000 used; a third call could pass 5000");
    assert_eq!(run["tokens_used"], 4000);
    assert!(run["message"].as_str().unwrap().starts_with("Stopped at the token limit"), "{run}");
    assert_eq!(run["results"]["comparison"]["verdict"], "none");
}

#[tokio::test]
async fn a_spend_refusal_stops_the_run_with_its_message() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| ok("x"))).await;
    let model = "evaltest-noprice";
    crate::providers::set_test_base_url(model, Some(m.url.clone()));
    let req = json!({ "provider": "openai", "model_id": model, "privacy_class": "api_ok",
                      "a": {}, "b": { "temperature": 0.9 }, "trials": 1, "budget_usd": 5.0 });
    let run = finished(&e, &req).await;
    assert_eq!(run["status"], "stopped_spend", "{run}");
    assert!(run["message"].as_str().unwrap().contains("No price"), "{run}");
    assert_eq!((m.hits(), run["done_trials"].as_i64()), (0, Some(0)));
    let (_, est) = call(&e.app, "POST", "/api/benchmark/estimate", ROOT, Some(req)).await;
    assert!(est["max_usd"].is_null(), "price unknown: {est}");
    crate::providers::set_test_base_url(model, None);
}

#[tokio::test]
async fn local_only_switched_on_mid_run_stops_further_calls() {
    let e = env();
    let db = e.db.clone();
    let respond: Responder = Arc::new(move |_: &Value| {
        db.set_setting(crate::privacy::LOCK_SETTING_KEY, &json!({ "enabled": true }), true).unwrap();
        ok("x")
    });
    let m = mock(OPEN, respond).await;
    let mut req = local(&m);
    req["provider"] = json!("openai_compat");
    // Under Local Only this provider is refused before anything is sent.
    assert_eq!(build(&e, &req).unwrap_err().0, StatusCode::FORBIDDEN);
    req["privacy_class"] = json!("api_ok");
    let run = finished(&e, &req).await;
    assert_eq!(run["status"], "stopped_privacy", "{run}");
    assert_eq!(m.hits(), 1, "nothing more was sent after the lock");
    assert!(run["message"].as_str().unwrap().contains("Local Only"));
}

#[tokio::test]
async fn cancel_stops_the_call_in_flight_and_only_one_run_goes_at_a_time() {
    let e = env();
    let m = mock(0, Arc::new(|_: &Value| ok("x"))).await;
    let (id, job) = start(&e, &local(&m)).await;
    until("the first call", || m.hits() == 1).await;
    let (st, v) = call(&e.app, "POST", "/api/benchmark/run", ROOT, Some(local(&m))).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(v["error"].as_str().unwrap().contains("already going"));
    let (_, status) = call(&e.app, "GET", &format!("/api/benchmark/runs/{id}/status"), ROOT, None).await;
    assert_eq!((status["status"].as_str(), status["total_trials"].as_i64()), (Some("running"), Some(50)));
    let (st, _) = call(&e.app, "POST", &format!("/api/benchmark/runs/{id}/cancel"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(5), job).await.expect("cancel must not wait for the model").unwrap();
    let run = detail(&e, &id).await;
    assert_eq!(run["status"], "cancelled", "{run}");
    assert_eq!(m.hits(), 1);
    assert!(run["tokens_used"].as_i64().unwrap() > 1024, "the call that was sent is counted");
    let (st, _) = call(&e.app, "POST", &format!("/api/benchmark/runs/{id}/cancel"), ROOT, None).await;
    assert_eq!(st, StatusCode::CONFLICT);
    let actions: Vec<String> = e
        .db
        .list_audit_log()
        .unwrap()
        .iter()
        .filter(|a| a["session_id"] == "benchmark")
        .map(|a| a["tool_name"].as_str().unwrap_or_default().to_string())
        .collect();
    for action in ["eval_start", "eval_cancel", "eval_finish"] {
        assert!(actions.iter().any(|a| a == action), "{action}: {actions:?}");
    }
    let audit = serde_json::to_string(&e.db.list_audit_log().unwrap()).unwrap();
    assert!(!audit.contains("INV-7731"), "no prompt text in the audit log");
    // The slot is free again.
    m.gate.add_permits(OPEN);
    assert_eq!(finished(&e, &local(&m)).await["status"], "done");
}

/// A run has a Cancel button, so a local model gets the longer limit.
#[tokio::test]
async fn a_call_of_a_run_waits_as_long_as_a_stoppable_one() {
    use crate::providers::net::{SHORT_WAITS, TEST_WAITS};
    TEST_WAITS.set(Some(SHORT_WAITS));
    let e = env();
    let m = mock(0, Arc::new(|_: &Value| ok("x"))).await;
    let (id, job) = start(&e, &local(&m)).await;
    until("the first call", || m.hits() == 1).await;
    let asked = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(20), async {
        while m.hits() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the next call");
    // Between the two limits: the one without Stop is 800 ms.
    assert!(asked.elapsed() > Duration::from_millis(1100), "{:?}", asked.elapsed());
    let (st, _) = call(&e.app, "POST", &format!("/api/benchmark/runs/{id}/cancel"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK);
    job.await.unwrap();
}

#[tokio::test]
async fn a_run_in_progress_shows_no_reply_and_no_expected_answer() {
    let e = env();
    // Ten right replies, then the model hangs.
    let m = mock(10, Arc::new(|b: &Value| ok(right(&task_of(b))))).await;
    let (id, job) = start(&e, &local(&m)).await;
    until("ten trials", || store::trial_count(&e.db, &id).unwrap() == 10).await;
    let run = detail(&e, &id).await;
    assert_eq!((run["status"].as_str(), run["done_trials"].as_i64()), (Some("running"), Some(10)));
    assert!(run.get("results").is_none(), "{run}");
    let shown = run.to_string();
    for t in tasks::tasks() {
        assert!(!shown.contains(&right(&t)) && !shown.contains(&t.prompt), "{}", t.id);
    }
    assert!(runner::cancel(&e.db, &id));
    job.await.unwrap();
}

#[tokio::test]
async fn expected_answers_never_reach_the_model() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| ok("no idea"))).await;
    for strategy in ["debate", "cascade"] {
        let mut req = local(&m);
        req["b"] = json!({ "strategy": strategy });
        assert_eq!(finished(&e, &req).await["status"], "done");
    }
    let sent: Vec<String> =
        m.bodies.lock().unwrap().iter().flat_map(|b| b["messages"].as_array().unwrap().clone()).map(|m| {
            m["content"].as_str().unwrap().to_string()
        }).collect();
    assert!(sent.len() > 100);
    for t in tasks::tasks() {
        let answer_keys: Vec<String> = match t.grader {
            Grader::Json(v) | Grader::Exact(v) => vec![v.into()],
            Grader::Final(v) => vec![format!("FINAL: {v}")],
            Grader::Evidence { .. } => vec![right(&t)],
            Grader::Tool { args, .. } => vec![args.into()],
            Grader::Code { tests } => tests.lines().map(str::to_string).collect(),
        };
        for key in answer_keys {
            assert!(sent.iter().all(|m| !m.contains(&key)), "expected answer of {} was sent", t.id);
        }
    }
    // No tools are offered to the model.
    assert!(m.bodies.lock().unwrap().iter().all(|b| b.get("tools").is_none()));
}

#[tokio::test]
async fn an_unfinished_run_from_before_a_restart_is_interrupted() {
    let e = env();
    store::insert_run(&e.db, "eval_old", 50, &json!({ "trials": 1 })).unwrap();
    for path in ["/api/benchmark/runs/eval_old", "/api/benchmark/runs/eval_old/status"] {
        let (_, v) = call(&e.app, "GET", path, ROOT, None).await;
        assert_eq!(v["status"], "interrupted", "{v}");
        assert!(v["message"].as_str().unwrap().starts_with("Interrupted"));
    }
    let (_, list) = call(&e.app, "GET", "/api/benchmark/runs", ROOT, None).await;
    assert_eq!(list[0]["status"], "interrupted", "{list}");
    assert_eq!(detail(&e, "eval_old").await["results"]["comparison"]["verdict"], "none");
}

#[tokio::test]
async fn old_saved_rows_are_listed_as_not_measured_and_left_alone() {
    let e = env();
    let payload = json!({ "provider": "local_builtin", "model_id": "qwen3-4b-local",
        "rows": [ { "accuracy": 0.94, "total_tokens": 7 } ], "recommendation_plain_language": "Measured on x" })
    .to_string();
    e.db.with_conn(|c| {
        c.execute(
            "INSERT INTO benchmark_runs (id, suite, payload_json, created_at) VALUES ('old1', 'coding+extraction', ?1, '2026-01-01T00:00:00Z')",
            [&payload],
        )?;
        Ok(())
    })
    .unwrap();
    let (_, list) = call(&e.app, "GET", "/api/benchmark/runs", ROOT, None).await;
    assert_eq!(list[0]["measured"], false, "{list}");
    let one = detail(&e, "old1").await;
    for v in [list.to_string(), one.to_string()] {
        assert!(!v.contains("0.94") && !v.contains("accuracy") && !v.contains("Measured on"), "{v}");
    }
    let kept: String = e
        .db
        .with_conn(|c| Ok(c.query_row("SELECT payload_json FROM benchmark_runs WHERE id = 'old1'", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(kept, payload);
}

#[tokio::test]
async fn agents_helpers_and_phones_get_403() {
    use crate::principal::{Cap, DeviceScope, IssueAgent, IssueDevice};
    let e = env();
    let session = e.db.create_session("s", "local_only", "m", "llamacpp", "Auto", "Simple", "native").unwrap();
    let (agent, agent_token) = crate::principal::issue_agent(
        &e.db,
        &IssueAgent {
            agent_id: "a1".into(),
            session_id: session.id.clone(),
            caps: vec![Cap::ToolsCall, Cap::Delegate],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: Some(1),
        },
    )
    .unwrap();
    let (st, helper) =
        call(&e.app, "POST", "/api/principals/agents/delegate", &agent_token, Some(json!({ "caps": ["tools.call"] }))).await;
    assert!(st.is_success(), "{st} {helper}");
    let helper_token = helper["token"].as_str().unwrap().to_string();
    let (device, phone_token) = crate::principal::issue_device(
        &e.db,
        &IssueDevice { name: "p".into(), scopes: vec![DeviceScope::ReadApprovals], ttl_days: None },
    )
    .unwrap();
    store::insert_run(&e.db, "eval_x", 1, &json!({})).unwrap();
    let body = json!({ "provider": "llamacpp", "model_id": "m", "a": {}, "b": { "strategy": "vote" } });
    let routes = [
        ("POST", "estimate", Some(body.clone())),
        ("POST", "run", Some(body.clone())),
        ("GET", "runs", None),
        ("GET", "runs/eval_x", None),
        ("GET", "runs/eval_x/status", None),
        ("POST", "runs/eval_x/cancel", None),
    ];
    for (method, path, body) in &routes {
        let uri = format!("/api/benchmark/{path}");
        for token in [&agent_token, &helper_token, &phone_token] {
            let (st, v) = call(&e.app, method, &uri, token, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{uri}: {v}");
        }
        // The handlers refuse on their own, without the middleware allowlist.
        for who in [Principal::Agent(agent.clone()), Principal::Device(device.clone())] {
            let bare = Router::new()
                .nest("/api", super::routes::routes())
                .layer(Extension(who))
                .with_state(e.state.clone());
            let (st, v) = call(&bare, method, &uri, ROOT, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{uri}: {v}");
        }
    }
    assert_eq!(store::list_runs(&e.db).unwrap().len(), 1, "nothing was started");
}

// ---------------------------------------------------------------------------
// Skills and adapters
// ---------------------------------------------------------------------------

const SKILL_BODY: &str = "Check units before you answer.";

fn add_skill(e: &Env, name: &str) {
    use crate::skill_packs::{scan, source, store as skills};
    let md = format!("---\nname: {name}\ndescription: d\n---\n{SKILL_BODY}\n");
    let files = vec![source::SkillFile { path: "SKILL.md".into(), body: md, executable: false }];
    let front = source::front_matter(&files[0].body).unwrap().0;
    let snap = source::Snapshot {
        source_repo: ".".into(),
        source_path: name.into(),
        commit: "a".repeat(40),
        files,
        front,
        unused_licenses: Vec::new(),
    };
    let report = scan::scan(&snap.files, &snap.front, true);
    let sha = skills::content_sha256(snap.files.iter().map(|f| (f.path.as_str(), f.body.as_str())));
    let got = skills::import(&e.db, &snap, report, sha, "owner").unwrap();
    // Not approved yet: refused.
    assert!(plan::load_skill(&e.db, name).is_err());
    let d = skills::detail(&e.db, &got.version_id).unwrap();
    skills::decide(&e.db, &got.version_id, true, &got.content_sha256, d["findings_sha256"].as_str().unwrap(), "owner")
        .unwrap();
    assert!(plan::load_skill(&e.db, name).is_err(), "approved but not switched on");
    skills::activate(&e.db, name, &got.version_id).unwrap();
}

#[tokio::test]
async fn a_skill_arm_sends_the_approved_text_and_stops_when_it_is_turned_off() {
    let e = env();
    add_skill(&e, "units");
    let respond: Responder = Arc::new(|b: &Value| {
        let with = b.to_string().contains(SKILL_BODY);
        Reply { status: 200, content: "x".into(), usage: Some((if with { 130 } else { 100 }, 10, None)) }
    });
    let m = mock(OPEN, respond).await;
    let mut req = local(&m);
    req["b"] = json!({ "skill": "units" });
    let run = finished(&e, &req).await;
    assert_eq!(run["status"], "done", "{run}");
    let sent = m.bodies.lock().unwrap().clone();
    assert_eq!(sent.iter().filter(|b| b.to_string().contains(SKILL_BODY)).count(), 25);
    assert_eq!(run["results"]["skill_overhead_tokens"].as_f64(), Some(30.0));
    let pin = &run["provenance"]["arms"][1]["skill"];
    assert!(pin["version_id"].is_string() && pin["content_sha256"].is_string(), "{pin}");
    assert!(!run["provenance"].to_string().contains(SKILL_BODY));

    let db = e.db.clone();
    let m = mock(OPEN, Arc::new(move |_: &Value| {
        crate::skill_packs::store::disable(&db, "units").unwrap();
        ok("x")
    }))
    .await;
    req["endpoint"] = json!(m.url);
    let run = finished(&e, &req).await;
    assert_eq!(run["status"], "stopped_changed", "{run}");
    let with_skill = m.bodies.lock().unwrap().iter().filter(|b| b.to_string().contains(SKILL_BODY)).count();
    assert_eq!(with_skill, 1, "no call used the skill after it was turned off");
    assert!(build(&e, &req).is_err(), "a skill that is off is refused");
}

/// A minimal GGUF file: string metadata and zeroed F32 tensors.
fn gguf(kv: &[(&str, &str)], tensors: &[(&str, &[u64])]) -> Vec<u8> {
    fn string(out: &mut Vec<u8>, s: &str) {
        out.extend_from_slice(&(s.len() as u64).to_le_bytes());
        out.extend_from_slice(s.as_bytes());
    }
    let mut out = b"GGUF".to_vec();
    out.extend_from_slice(&3u32.to_le_bytes());
    out.extend_from_slice(&(tensors.len() as u64).to_le_bytes());
    out.extend_from_slice(&(kv.len() as u64).to_le_bytes());
    for (k, v) in kv {
        string(&mut out, k);
        out.extend_from_slice(&8u32.to_le_bytes());
        string(&mut out, v);
    }
    let mut offset = 0u64;
    for (name, dims) in tensors {
        string(&mut out, name);
        out.extend_from_slice(&(dims.len() as u32).to_le_bytes());
        for d in *dims {
            out.extend_from_slice(&d.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&offset.to_le_bytes());
        offset += (dims.iter().product::<u64>() * 4).div_ceil(32) * 32;
    }
    out.resize(out.len().div_ceil(32) * 32 + offset as usize, 0);
    out
}

#[tokio::test]
async fn an_adapter_arm_uses_only_the_registered_served_id() {
    let e = env();
    let path = e.dir.path().join("adapter.gguf");
    std::fs::write(
        &path,
        gguf(
            &[("general.type", "adapter"), ("adapter.type", "lora"), ("general.architecture", "llama")],
            &[
                ("blk.0.ffn_up.weight.lora_a", &[16, 4]),
                ("blk.0.ffn_up.weight.lora_b", &[4, 16]),
                ("token_embd.weight.lora_a", &[4, 32]),
                ("token_embd.weight.lora_b", &[4, 16]),
            ],
        ),
    )
    .unwrap();
    crate::model_integrity::observe(&e.db, &path).unwrap();
    const MIT: &str = "MIT License\n\nPermission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the \"Software\"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:\n\nThe above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.\n\nTHE SOFTWARE IS PROVIDED \"AS IS\", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED.\n";
    let link = |role: &str| json!({ "role": role, "name": format!("{role} weights"), "spdx": "MIT", "text": MIT });
    let manifest = json!({ "manifest_version": 1, "name": "tuned", "adapter_path": path, "expected_sha256": null,
        "base": { "name": "fake-model", "path": null }, "rank": 4,
        "serving": { "engine": "llama_cpp", "scale": 1.0, "context": null }, "served_as": ["fake-model-tuned"],
        "license_chain": [link("base"), link("adapter")], "author_claims": null });
    let again = manifest.clone();
    let (st, v) = call(&e.app, "POST", "/api/lora-adapters", ROOT, Some(manifest)).await;
    assert_eq!(st, StatusCode::OK, "{v}");

    let m = mock(OPEN, Arc::new(|_: &Value| ok("x"))).await;
    let mut req = local(&m);
    req["b"] = json!({ "adapter": "tuned" });
    let run = finished(&e, &req).await;
    assert_eq!(run["status"], "done", "{run}");
    let models: Vec<String> = m.bodies.lock().unwrap().iter().map(|b| b["model"].as_str().unwrap().into()).collect();
    for id in ["fake-model", "fake-model-tuned"] {
        assert_eq!(models.iter().filter(|x| *x == id).count(), 25, "{id}");
    }

    let mut other = req.clone();
    other["model_id"] = json!("another-model");
    assert!(build(&e, &other).unwrap_err().1.contains("not the base"));
    let mut unknown = req.clone();
    unknown["b"] = json!({ "adapter": "nope" });
    assert!(build(&e, &unknown).is_err());
    let mut wrong_engine = req.clone();
    wrong_engine["provider"] = json!("ollama");
    assert!(build(&e, &wrong_engine).is_err());
    let db = e.db.clone();
    let removing = mock(OPEN, Arc::new(move |_: &Value| {
        let _ = crate::lora_adapters::store::remove(&db, "tuned");
        ok("x")
    }))
    .await;
    let mut during = req.clone();
    during["endpoint"] = json!(removing.url);
    let run = finished(&e, &during).await;
    assert_eq!(run["status"], "stopped_changed", "{run}");
    let tuned = removing.bodies.lock().unwrap().iter().filter(|b| b["model"] == "fake-model-tuned").count();
    assert!(tuned <= 1, "no call used the adapter after it was removed: {tuned}");
    let (st, v) = call(&e.app, "POST", "/api/lora-adapters", ROOT, Some(again)).await;
    assert_eq!(st, StatusCode::OK, "{v}");

    // The adapter file changes: the model gate refuses it.
    std::fs::write(&path, b"GGUF changed").unwrap();
    assert_eq!(build(&e, &req).unwrap_err().0, StatusCode::CONFLICT);
}

fn info(trials_per_arm: u32, paid: bool, unreadable: usize) -> stats::RunInfo<'static> {
    stats::RunInfo { changed: "temperature", trials_per_arm, complete: true, paid, unreadable }
}

/// Trials for the first `n` tasks: every A fails; B passes the first `b_passes`.
fn graded(n: usize, b_passes: usize) -> Vec<store::Trial> {
    let mut out = Vec::new();
    for (i, task) in tasks::tasks().iter().take(n).enumerate() {
        for (arm, passed) in [(stats::ARMS[0], false), (stats::ARMS[1], i < b_passes)] {
            out.push(store::Trial {
                arm: arm.into(),
                task_id: task.id.into(),
                trial: 1,
                outcome: if passed { "passed" } else { "failed" }.into(),
                usage_reported: true,
                ..Default::default()
            });
        }
    }
    out
}

#[test]
fn fewer_than_ten_tasks_give_no_winner_and_no_interval() {
    let compare = |n, b_passes| {
        stats::results(&tasks::tasks(), &graded(n, b_passes), &info(3, true, 0))["comparison"].clone()
    };
    // Every difference equal: the bootstrap interval would be a single point
    // above 0, which must not be read as a winner from a handful of tasks.
    for n in [2, 9] {
        let c = compare(n, n);
        assert_eq!(c["verdict"], "too_few", "{c}");
        assert_eq!(c["tasks"], n, "{c}");
        assert!(c["low"].is_null() && c["high"].is_null() && c["difference"].is_null(), "{c}");
        let said = c["sentence"].as_str().unwrap();
        assert!(said.starts_with(&format!("Too few tasks were graded in both to compare ({n};")), "{said}");
        assert!(!said.contains("more than"), "{said}");
    }
    let c = compare(10, 10);
    assert_eq!(c["verdict"], "b", "{c}");
    assert_eq!((c["low"].as_f64(), c["high"].as_f64()), (Some(1.0), Some(1.0)));
    let said = c["sentence"].as_str().unwrap();
    assert!(said.contains("B solved more than A") && said.contains("10 tasks, up to 3 trials each"), "{said}");
    assert_eq!(compare(10, 0)["verdict"], "unclear");
    // Four tasks all one way can happen by chance (p = 0.125); six cannot.
    let four = compare(10, 4);
    assert_eq!(four["verdict"], "unclear", "{four}");
    assert!(four["low"].as_f64().unwrap() > 0.0, "the interval alone would name a side: {four}");
    assert_eq!(compare(10, 6)["verdict"], "b");
    assert_eq!(stats::sign_test(4, 0), 0.125);
    assert_eq!(stats::sign_test(0, 6), 0.03125);
    let all_reported = stats::results(&tasks::tasks(), &graded(10, 5), &info(1, true, 0));
    assert!(all_reported["cost_note"].is_null());
    assert_eq!(all_reported["arms"][0]["upper_bound"], false);
}

#[tokio::test]
async fn a_model_file_changed_during_a_run_stops_it_before_the_next_call() {
    let e = env();
    let path = e.dir.path().join("eval-model.gguf");
    std::fs::write(&path, gguf(&[("general.type", "model"), ("general.architecture", "llama")], &[])).unwrap();
    crate::model_integrity::observe(&e.db, &path).unwrap();
    let changed = path.clone();
    let respond: Responder = Arc::new(move |_: &Value| {
        let mut bytes = std::fs::read(&changed).unwrap();
        bytes.push(0);
        std::fs::write(&changed, bytes).unwrap();
        ok("x")
    });
    let m = mock(OPEN, respond).await;
    let mut req = local(&m);
    req["model_id"] = json!("eval-model.gguf");
    let run = finished(&e, &req).await;
    assert_eq!(run["status"], "stopped_integrity", "{run}");
    assert_eq!(m.hits(), 1, "no call follows the changed file");
    assert!(run["message"].as_str().unwrap().contains("integrity"), "{run}");
}

#[tokio::test]
async fn a_panic_in_the_job_is_reported_as_an_internal_error() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| ok("```python\nx = 1\n```"))).await;
    let broken: Verifier = Arc::new(|_, _| Box::pin(async { panic!("eval test: the verifier broke") }));
    let plan = build(&e, &local(&m)).unwrap_or_else(|r| panic!("refused: {}", r.1));
    let (id, job) = runner::launch(&e.db, &e.vault, plan, "owner", broken).unwrap();
    job.await.unwrap();
    let run = detail(&e, &id).await;
    assert_eq!(run["status"], "failed", "{run}");
    assert_eq!(run["message"], "The run stopped because of an internal error");
}

#[tokio::test]
async fn a_quote_that_does_not_show_the_answer_fails() {
    let v = verifier();
    let all = tasks::tasks();
    let task = |id: &str| all.iter().find(|t| t.id == id).unwrap();
    for (id, answer, quote) in [
        ("ev-01", "6 pm", "The reading room stays locked"),
        ("ev-02", "amber", "when power is low"),
        ("ev-02", "amber", "Replace both cells together"),
    ] {
        let reply = json!({ "answer": answer, "evidence": quote }).to_string();
        let g = grade(&task(id).grader, &reply, &v).await;
        assert_eq!(g.outcome, Outcome::Failed, "{id}: {quote}");
        assert!(g.reason.contains("quote"), "{}", g.reason);
    }
    for t in all.iter().filter(|t| t.category == "evidence") {
        let g = grade(&t.grader, &right(t), &v).await;
        assert_eq!(g.outcome, Outcome::Passed, "{}: {}", t.id, g.reason);
    }
}

/// The real sandboxed verifier, with no stand-in. The line it prints goes
/// straight to stderr so that CI logs show which case ran.
#[tokio::test]
async fn real_sandbox_grades_code_or_says_not_graded() {
    use std::io::Write;
    let all = tasks::tasks();
    let task = all.iter().find(|t| t.id == "cd-02").unwrap();
    let v = super::sandbox_verifier();
    let right = "```python\ndef count_vowels(s):\n    return sum(c in 'aeiou' for c in s.lower())\n```";
    let wrong = "```python\ndef count_vowels(s):\n    return len(s)\n```";
    let right = grade(&task.grader, right, &v).await.outcome;
    let wrong = grade(&task.grader, wrong, &v).await.outcome;
    let case = match (right, wrong) {
        (Outcome::Passed, Outcome::Failed) => "sandbox ran: right = passed, wrong = failed",
        (Outcome::NotGraded, Outcome::NotGraded) => "no usable sandbox or Python: both not graded",
        other => panic!("real code grading gave {other:?}"),
    };
    writeln!(std::io::stderr(), "\neval code grading on {}: {case}", std::env::consts::OS).unwrap();
    // CI on Linux and macOS must run the code; "not graded" is a failure there.
    if cfg!(unix) && crate::sandbox::sandbox_required_for_test() {
        assert_eq!((right, wrong), (Outcome::Passed, Outcome::Failed), "{case}");
    }
}

fn only_status(run: &Value) -> (&str, &str) {
    (run["status"].as_str().unwrap(), run["message"].as_str().unwrap_or_default())
}

#[tokio::test]
async fn a_provider_that_always_fails_is_stopped_after_a_few_calls() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| Reply { status: 500, content: String::new(), usage: None })).await;
    let run = finished(&e, &local(&m)).await;
    let (status, message) = only_status(&run);
    assert_eq!(status, "stopped_errors", "{run}");
    assert!((5..=10).contains(&m.hits()), "{} calls", m.hits());
    assert!(message.contains("5 trials in a row failed") && message.contains("Last reason:"), "{message}");
}

/// Arm B is told apart by its temperature.
fn is_b(body: &Value) -> bool {
    body["temperature"].as_f64().is_some_and(|t| t > 0.5)
}

#[tokio::test]
async fn errors_are_counted_per_arm_and_reset_by_a_good_trial() {
    let fail = || Reply { status: 500, content: String::new(), usage: None };
    let e = env();
    let m = mock(OPEN, Arc::new(move |b: &Value| if is_b(b) { fail() } else { ok("x") })).await;
    let run = finished(&e, &local(&m)).await;
    assert_eq!(only_status(&run).0, "stopped_errors", "{run}");
    assert!(only_status(&run).1.contains("arm B"), "{run}");

    // Four failures, one answer, over and over: never five in a row.
    let e = env();
    let seen = Arc::new(Mutex::new([0usize; 2]));
    let m = mock(OPEN, Arc::new(move |b: &Value| {
        let mut n = seen.lock().unwrap();
        let i = usize::from(is_b(b));
        n[i] += 1;
        if n[i] % 5 == 0 {
            ok("x")
        } else {
            Reply { status: 500, content: String::new(), usage: None }
        }
    }))
    .await;
    let run = finished(&e, &local(&m)).await;
    assert_eq!(only_status(&run).0, "done", "{run}");
}

#[tokio::test]
async fn a_key_removed_after_the_plan_never_ends_as_done() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| ok("x"))).await;
    let model = "evaltest-nokey";
    crate::providers::set_test_base_url(model, Some(m.url.clone()));
    e.vault.set_key("deepseek", "sk-test-not-real".into());
    let price = crate::spend::prices::PriceRow {
        provider: "deepseek".into(),
        model_pattern: model.into(),
        match_kind: "exact".into(),
        input_per_m: 1.0,
        output_per_m: 1.0,
        cache_read_per_m: None,
        cache_write_per_m: None,
        source: "test".into(),
        effective_from: "2026-01-01".into(),
        expires_on: "2099-01-01".into(),
    };
    crate::spend::prices::upsert(&e.db, price).unwrap();
    let req = json!({ "provider": "deepseek", "model_id": model, "privacy_class": "api_ok",
                      "a": {}, "b": { "max_tokens": 2048 }, "trials": 1, "budget_usd": 5.0 });
    let plan = build(&e, &req).unwrap_or_else(|r| panic!("refused: {}", r.1));
    e.vault.set_key("deepseek", String::new());
    let (id, job) = runner::launch(&e.db, &e.vault, plan, "owner", verifier()).unwrap();
    job.await.unwrap();
    let run = detail(&e, &id).await;
    assert_eq!(only_status(&run).0, "stopped_errors", "{run}");
    assert_eq!(m.hits(), 0, "nothing could be sent");
    crate::providers::set_test_base_url(model, None);
}

#[tokio::test]
async fn token_counts_no_call_could_have_are_not_believed() {
    for (input, output) in [(1 << 60, 10), (-5, 10), (100, 1 << 60)] {
        let e = env();
        let m = mock(OPEN, Arc::new(move |_: &Value| Reply { status: 200, content: "x".into(), usage: Some((input, output, None)) }))
            .await;
        let run = finished(&e, &local(&m)).await;
        assert_eq!(only_status(&run).0, "done", "{input} {output}: {run}");
        for i in 0..2 {
            assert_eq!(arm(&run, i)["usage_not_reported"], 25, "{run}");
            let total = arm(&run, i)["total_tokens"].as_i64().unwrap();
            assert!((0..200_000).contains(&total), "{total}");
            assert_eq!((arm(&run, i)["upper_bound"].as_bool(), arm(&run, i)["cost_upper_bound"].as_bool()), (Some(true), Some(false)));
        }
    }
    // Sums of stored counts do not overflow either.
    let mut huge = graded(2, 0);
    for t in &mut huge {
        t.input_tokens = i64::MAX;
        t.output_tokens = i64::MAX;
    }
    let out = stats::results(&tasks::tasks(), &huge, &info(1, false, 0));
    assert_eq!(out["arms"][0]["total_tokens"], i64::MAX);
}

#[test]
fn errors_that_fall_on_one_arm_can_withdraw_the_verdict() {
    // B passes 7 of 10 graded tasks that A fails.
    let mut trials = graded(10, 7);
    let verdict = |t: &[store::Trial]| stats::results(&tasks::tasks(), t, &info(1, true, 0))["comparison"].clone();
    assert_eq!(verdict(&trials)["verdict"], "b");
    // B also errored on 8 other tasks that A passed.
    for task in tasks::tasks().iter().skip(10).take(8) {
        for (arm, outcome) in [(stats::ARMS[0], "passed"), (stats::ARMS[1], "error")] {
            trials.push(store::Trial { arm: arm.into(), task_id: task.id.into(), outcome: outcome.into(), ..Default::default() });
        }
    }
    let c = verdict(&trials);
    assert_eq!(c["verdict"], "unclear", "{c}");
    assert_eq!(c["errors"], json!([0, 8]));
    assert!(c["sentence"].as_str().unwrap().contains("counted as failures (A 0, B 8)"), "{c}");
}

#[tokio::test]
async fn unreadable_rows_are_counted_and_leave_no_winner_and_changed_tasks_show_no_prompt() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| ok("x"))).await;
    let run = finished(&e, &local(&m)).await;
    let id = run["id"].as_str().unwrap().to_string();
    assert_eq!(run["results"]["unreadable"], 0);
    assert_eq!(run["provenance"]["grader_version"], tasks::GRADER_VERSION);
    e.db.with_conn(|c| {
        c.execute("UPDATE eval_trials SET record_json = 'not json' WHERE task_id = 'ex-01' AND arm = 'A'", [])?;
        c.execute(
            "UPDATE eval_trials SET record_json = json_set(record_json, '$.format', 99) WHERE task_id = 'ex-02' AND arm = 'A'",
            [],
        )?;
        c.execute(
            "UPDATE eval_trials SET record_json = json_set(record_json, '$.prompt_sha256', 'old') WHERE task_id = 'ex-03'",
            [],
        )?;
        // A field added later is missing from this row: it still reads.
        c.execute("UPDATE eval_trials SET record_json = json_remove(record_json, '$.ms') WHERE task_id = 'ex-04'", [])?;
        Ok(())
    })
    .unwrap();
    let after = detail(&e, &id).await;
    assert_eq!(after["results"]["unreadable"], 2, "{after}");
    assert_eq!(after["results"]["comparison"]["verdict"], "none");
    assert!(after["results"]["comparison"]["sentence"].as_str().unwrap().contains("2 trials could not be read"));
    let rows = after["results"]["per_task"].as_array().unwrap();
    let row = |task: &str| rows.iter().find(|r| r["task_id"] == task).unwrap();
    assert!(row("ex-03")["prompt"].is_null() && row("ex-03")["category"] == "extraction", "{after}");
    assert!(row("ex-04")["prompt"].is_string());
    assert_eq!(rows.len(), 25);
}

#[tokio::test]
async fn replies_and_reasons_are_redacted_and_bounded() {
    let e = env();
    let key_like = "sk-proj-evaltest0123456789abcdefgh";
    let long = format!("{key_like} {}", "z".repeat(20_000));
    let m = mock(OPEN, Arc::new(move |_: &Value| ok(long.clone()))).await;
    let mut req = local(&m);
    req["b"] = json!({ "strategy": "debate" });
    let run = finished(&e, &req).await;
    assert_eq!(run["status"], "done", "{run}");
    assert!(!run.to_string().contains(key_like), "the excerpt holds the key");
    for task in run["results"]["per_task"].as_array().unwrap() {
        for side in ["a", "b"] {
            let excerpt = task[side]["trials"][0]["excerpt"].as_str().unwrap();
            assert!(!excerpt.is_empty() && excerpt.len() <= store::MAX_EXCERPT_BYTES, "{}", excerpt.len());
        }
    }
    // What a later call of a debate trial is fed back is bounded too.
    let bodies = m.bodies.lock().unwrap().clone();
    let critics: Vec<&Value> = bodies.iter().filter(|b| last_message(b).contains("\nAnswer:\n")).collect();
    assert_eq!(critics.len(), 25);
    for body in critics {
        let fed = last_message(body).matches('z').count();
        assert!(fed > 0 && fed <= 4096, "{fed}");
    }

    let said = format!("no such thing {key_like}");
    let m = mock(OPEN, Arc::new(move |_: &Value| Reply { status: 500, content: said.clone(), usage: None })).await;
    let run = finished(&e, &local(&m)).await;
    assert_eq!(run["status"], "stopped_errors", "{run}");
    assert!(!run.to_string().contains(key_like), "a reason holds the key: {run}");
}

#[test]
fn a_server_address_is_refused_for_a_vendor_that_has_its_own() {
    let e = env();
    let req = json!({ "provider": "openai", "model_id": "m", "privacy_class": "api_ok",
                      "endpoint": "https://example.com/v1", "a": {}, "b": { "temperature": 0.9 } });
    let refused = build(&e, &req).unwrap_err();
    assert_eq!(refused.0, StatusCode::BAD_REQUEST);
    assert!(refused.1.contains("server address"), "{}", refused.1);
}

// ---------------------------------------------------------------------------
// The budget of a whole run
// ---------------------------------------------------------------------------

/// A made-up price whose highest estimate of one call of 1024 output tokens is
/// $0.1024, and a little for the prompt. A reported reply of 10 output tokens
/// then costs $0.001.
fn made_up_price(e: &Env, model: &str, output_per_m: f64) {
    made_up_row(e, model, 0.000001, output_per_m);
}

fn made_up_row(e: &Env, model: &str, input_per_m: f64, output_per_m: f64) {
    crate::spend::prices::upsert(
        &e.db,
        crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: model.into(),
            match_kind: "exact".into(),
            input_per_m,
            output_per_m,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        },
    )
    .unwrap();
}

/// A paid model that is really the fake server.
async fn paid(e: &Env, model: &str, output_per_m: f64, permits: usize, respond: Responder) -> (Mock, Value) {
    let m = mock(permits, respond).await;
    crate::providers::set_test_base_url(model, Some(m.url.clone()));
    made_up_price(e, model, output_per_m);
    let req = json!({ "provider": "openai", "model_id": model, "privacy_class": "api_ok",
                      "a": {}, "b": { "temperature": 0.9 }, "trials": 1 });
    (m, req)
}

fn with_budget(req: &Value, usd: f64) -> Value {
    let mut req = req.clone();
    req["budget_usd"] = json!(usd);
    req
}

fn ledger_rows(e: &Env) -> i64 {
    e.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM spend_ledger", [], |r| r.get(0))?)).unwrap()
}

#[tokio::test]
async fn a_paid_run_without_a_usable_budget_is_refused_and_nothing_is_sent() {
    let e = env();
    let (m, req) = paid(&e, "evaltest-nobudget", 100.0, OPEN, Arc::new(|_: &Value| ok("x"))).await;
    for given in [None, Some(0.0), Some(-1.0), Some(100.01), Some(1e12)] {
        let body = given.map_or_else(|| req.clone(), |v| with_budget(&req, v));
        let (st, v) = call(&e.app, "POST", "/api/benchmark/run", ROOT, Some(body)).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{given:?}: {v}");
        let said = v["error"].as_str().unwrap();
        assert!(said.contains("budget") && said.ends_with("Nothing was sent."), "{given:?}: {said}");
    }
    // JSON cannot say these; a plan that holds them is refused all the same.
    for given in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut plan = build(&e, &req).unwrap_or_else(|r| panic!("refused: {}", r.1));
        plan.budget_usd = Some(given);
        let refused = runner::launch(&e.db, &e.vault, plan, "owner", verifier()).expect_err("refused");
        assert_eq!(refused.0, StatusCode::BAD_REQUEST, "{given}");
    }
    assert_eq!((m.hits(), ledger_rows(&e)), (0, 0));
    assert!(store::list_runs(&e.db).unwrap().is_empty(), "no run was recorded");
    // An estimate needs no budget.
    let (st, est) = call(&e.app, "POST", "/api/benchmark/estimate", ROOT, Some(req)).await;
    assert_eq!(st, StatusCode::OK, "{est}");
    crate::providers::set_test_base_url("evaltest-nobudget", None);
}

#[tokio::test]
async fn a_local_run_needs_no_budget_and_says_none_was_set() {
    let e = env();
    let m = mock(OPEN, Arc::new(|_: &Value| ok("x"))).await;
    let run = finished(&e, &local(&m)).await;
    assert_eq!(run["status"], "done", "{run}");
    assert!(run["budget_usd"].is_null() && run["spent_usd"].is_null(), "not 0: {run}");
    assert_eq!(run["results"]["partial"], false);
    // Nor does a run saved before there were budgets.
    store::insert_run(&e.db, "eval_before", 50, &json!({ "trials": 1, "endpoint_kind": "third_party" })).unwrap();
    let old = detail(&e, "eval_before").await;
    assert!(old["budget_usd"].is_null() && old["spent_usd"].is_null(), "{old}");
}

#[tokio::test]
async fn the_call_that_would_go_over_the_budget_is_not_sent_and_the_results_are_partial() {
    let e = env();
    let model = "evaltest-overbudget";
    let (m, req) = paid(&e, model, 100.0, OPEN, Arc::new(|_: &Value| ok("x"))).await;
    // $0.001 a call spent: the 12th call would need $0.011 + $0.1024.
    let run = finished(&e, &with_budget(&req, 0.1125)).await;
    assert_eq!(run["status"], "stopped_budget", "{run}");
    assert!(run["message"].as_str().unwrap().starts_with("Stopped: the budget of $0.1125 was reached."), "{run}");
    assert_eq!(m.hits(), 11);
    assert_eq!(ledger_rows(&e), 11, "the refused call reserved nothing");
    assert_eq!(run["budget_usd"], 0.1125);
    assert!((run["spent_usd"].as_f64().unwrap() - 0.011).abs() < 1e-6, "{run}");
    assert_eq!(run["results"]["partial"], true);
    let c = &run["results"]["comparison"];
    assert_eq!(c["verdict"], "none", "{c}");
    assert!(c["sentence"].as_str().unwrap().starts_with("Partial results:"), "{c}");
    assert!(c.get("difference").is_none() && c.get("pass_to_fail").is_none(), "{c}");
    crate::providers::set_test_base_url(model, None);
}

#[tokio::test]
async fn a_failed_call_that_was_sent_counts_against_the_budget() {
    let e = env();
    let model = "evaltest-failedbudget";
    let fails: Responder = Arc::new(|_: &Value| Reply { status: 500, content: String::new(), usage: None });
    let (m, req) = paid(&e, model, 100.0, OPEN, fails).await;
    let run = finished(&e, &with_budget(&req, 0.25)).await;
    assert_eq!(run["status"], "stopped_budget", "{run}");
    assert_eq!(m.hits(), 2, "two reservations of $0.1024 are held; a third does not fit");
    let spent = run["spent_usd"].as_f64().unwrap();
    assert!(spent > 0.2 && spent <= 0.25, "{spent}");
    crate::providers::set_test_base_url(model, None);
}

fn paid_request(model: &str) -> crate::providers::GenerationRequest {
    crate::providers::GenerationRequest {
        provider: "openai".into(),
        model_id: model.into(),
        endpoint: None,
        privacy_class: "api_ok".into(),
        explanation_level: "Eval".into(),
        messages: vec![crate::providers::ChatMessage { role: "user".into(), content: "hi".into() }],
        temperature: 0.2,
        max_tokens: 1024,
        context_limit: 8192,
    }
}

#[test]
fn two_trials_at_once_cannot_both_slip_under_the_budget() {
    let e = env();
    made_up_price(&e, "evaltest-atonce", 100.0);
    // Room for three reservations of $0.1024.
    let money = super::budget::whole_run("owner", Some(0.35));
    let limits = crate::spend::RunLimits { max_usd: 0.5, max_steps: 8 };
    let req = paid_request("evaltest-atonce");
    let start = std::sync::Barrier::new(8);
    // The permits are kept: a dropped one that was not sent is released.
    let got: Vec<_> = std::thread::scope(|s| {
        let trials: Vec<_> = (0..8)
            .map(|_| {
                s.spawn(|| {
                    start.wait();
                    super::budget::reserve(&e.db, &money, Default::default(), limits, &req)
                })
            })
            .collect();
        trials.into_iter().map(|t| t.join().unwrap()).collect()
    });
    assert_eq!(got.iter().filter(|r| r.is_ok()).count(), 3);
    assert!(got.iter().filter_map(|r| r.as_ref().err()).all(|r| r.status == super::budget::STOPPED));
    assert!(store::spent_usd(&e.db, money.id()).unwrap() <= 0.35);
}

#[test]
fn the_caps_of_one_trial_still_apply_under_a_budget() {
    let e = env();
    made_up_price(&e, "evaltest-trialcap", 100.0);
    let money = super::budget::whole_run("owner", Some(50.0));
    let limits = crate::spend::RunLimits { max_usd: 0.15, max_steps: 2 };
    let req = paid_request("evaltest-trialcap");
    let ask = |calls, usd| super::budget::reserve(&e.db, &money, super::budget::TrialUse { calls, usd }, limits, &req);
    let refused = ask(1, 0.1).unwrap_err();
    assert_eq!(refused.status, "stopped_spend");
    assert!(refused.message.contains("for one trial"), "{}", refused.message);
    assert_eq!(store::spent_usd(&e.db, money.id()).unwrap(), 0.0, "released: nothing was sent");
    assert_eq!(ask(0, f64::NAN).unwrap_err().status, "stopped_spend", "not a number refuses");
    let refused = ask(2, 0.0).unwrap_err();
    assert_eq!(refused.status, "stopped_spend");
    assert!(refused.message.contains("model calls"), "{}", refused.message);
    assert!(ask(1, 0.0).is_ok());
}

#[tokio::test]
async fn a_trial_dearer_than_its_own_cap_is_not_sent_whatever_the_budget() {
    let e = env();
    let model = "evaltest-dear";
    // $1.024 a call, over the $0.50 of one trial and under the provider's $5.
    let (m, req) = paid(&e, model, 1000.0, OPEN, Arc::new(|_: &Value| ok("x"))).await;
    let run = finished(&e, &with_budget(&req, 50.0)).await;
    assert_eq!(run["status"], "stopped_spend", "{run}");
    assert_eq!((m.hits(), run["spent_usd"].as_f64()), (0, Some(0.0)), "{run}");
    crate::providers::set_test_base_url(model, None);
}

#[tokio::test]
async fn a_run_interrupted_by_a_restart_counts_what_it_had_spent() {
    let e = env();
    let model = "evaltest-restart";
    let (m, req) = paid(&e, model, 100.0, 0, Arc::new(|_: &Value| ok("x"))).await;
    let (id, job) = start(&e, &with_budget(&req, 1.0)).await;
    until("the first call", || m.hits() == 1).await;
    job.abort();
    assert!(job.await.is_err());
    // A gateway that was killed leaves the row as reserved.
    e.db.with_conn(|c| Ok(c.execute("UPDATE spend_ledger SET status = 'reserved'", [])?)).unwrap();
    let run = detail(&e, &id).await;
    assert_eq!(run["status"], "interrupted", "{run}");
    assert_eq!(run["budget_usd"], 1.0);
    assert!((run["spent_usd"].as_f64().unwrap() - 0.1024).abs() < 1e-6, "{run}");
    assert_eq!(run["results"]["partial"], true);
    crate::providers::set_test_base_url(model, None);
}

#[tokio::test]
async fn the_cap_of_one_trial_counts_what_the_ledger_holds_not_the_cost_shown() {
    let e = env();
    let model = "evaltest-trialheld-renamed";
    // Another model answers: each call costs $0.002 as computed, and its
    // $0.2048 stays held. A third would pass the $0.50 of one trial.
    let (m, mut req) = paid(&e, model, 200.0, OPEN, Arc::new(|_: &Value| ok("x"))).await;
    req["b"] = json!({ "strategy": "vote" });
    let run = finished(&e, &with_budget(&req, 50.0)).await;
    assert_eq!(run["status"], "stopped_spend", "{run}");
    assert!(run["message"].as_str().unwrap().contains("for one trial"), "{run}");
    assert_eq!(m.hits(), 2);
    let shown = arm(&run, 1)["total_cost_usd"].as_f64().unwrap();
    assert!((shown - 0.004).abs() < 1e-6, "the cost shown is the computed one: {shown}");
    assert!((run["spent_usd"].as_f64().unwrap() - 0.4096).abs() < 1e-6, "{run}");
    crate::providers::set_test_base_url(model, None);
}

#[tokio::test]
async fn the_budget_message_keeps_the_hint_about_a_missing_price_row() {
    let e = env();
    let model = "evaltest-hint-renamed";
    let (m, req) = paid(&e, model, 100.0, OPEN, Arc::new(|_: &Value| ok("x"))).await;
    let run = finished(&e, &with_budget(&req, 0.25)).await;
    assert_eq!((run["status"].as_str(), m.hits()), (Some("stopped_budget"), 2), "{run}");
    let said = run["message"].as_str().unwrap();
    assert!(said.contains("Some answers came from 'evaltest-hint-renamed-mini'"), "{said}");
    crate::providers::set_test_base_url(model, None);
}

#[tokio::test]
async fn every_call_of_a_strategy_counts_against_one_budget() {
    let e = env();
    let model = "evaltest-votebudget";
    let silent: Responder = Arc::new(|_: &Value| Reply { status: 200, content: "x".into(), usage: None });
    let (m, mut req) = paid(&e, model, 100.0, OPEN, silent).await;
    req["b"] = json!({ "strategy": "vote" });
    // Two reservations of $0.1024 fit; the vote's third call does not.
    let run = finished(&e, &with_budget(&req, 0.25)).await;
    assert_eq!((run["status"].as_str(), m.hits()), (Some("stopped_budget"), 2), "{run}");
    assert!(run["spent_usd"].as_f64().unwrap() <= 0.25, "{run}");
    crate::providers::set_test_base_url(model, None);
}

#[tokio::test]
async fn a_price_changed_during_a_run_is_checked_at_the_new_price() {
    let e = env();
    let model = "evaltest-newprice";
    let db = e.db.clone();
    let raises: Responder = Arc::new(move |_: &Value| {
        let row = crate::spend::prices::PriceRow {
            provider: "openai".into(),
            model_pattern: "evaltest-newprice".into(),
            match_kind: "exact".into(),
            input_per_m: 0.000001,
            output_per_m: 400.0,
            cache_read_per_m: None,
            cache_write_per_m: None,
            source: "test".into(),
            effective_from: "2026-01-01".into(),
            expires_on: "2099-01-01".into(),
        };
        crate::spend::prices::upsert(&db, row).unwrap();
        ok("x")
    });
    // At the old price all 50 calls would fit; at the new one the next
    // ($0.4096) does not.
    let (m, req) = paid(&e, model, 100.0, OPEN, raises).await;
    let run = finished(&e, &with_budget(&req, 0.3)).await;
    assert_eq!((run["status"].as_str(), m.hits()), (Some("stopped_budget"), 1), "{run}");
    crate::providers::set_test_base_url(model, None);
}

#[test]
fn a_paid_call_in_a_run_without_a_budget_is_not_sent() {
    let e = env();
    let limits = crate::spend::RunLimits { max_usd: 0.5, max_steps: 8 };
    // Also at a price of 0.000001 an answer, next to nothing, and with a price
    // row of 0 and 0: a paid provider stays paid.
    let rows = [("evaltest-none", 0.000001, 100.0), ("evaltest-next-to-free", 0.000001, 0.000001), ("evaltest-zero", 0.0, 0.0)];
    for (model, input, output) in rows {
        made_up_row(&e, model, input, output);
        let money = super::budget::whole_run("owner", None);
        let refused = super::budget::reserve(&e.db, &money, Default::default(), limits, &paid_request(model)).unwrap_err();
        assert_eq!(
            (refused.status, refused.message.as_str()),
            ("stopped_spend", "This run has no budget, so a paid call was not sent.")
        );
        assert_eq!(store::spent_usd(&e.db, money.id()).unwrap(), 0.0);
    }
}

#[tokio::test]
async fn what_cannot_be_read_is_not_known_rather_than_0_or_none() {
    let e = env();
    let provenance = json!({ "trials": 1, "budget_usd": 2.0, "spend_run_id": "run_x" });
    store::insert_run(&e.db, "eval_money", 50, &provenance).unwrap();
    let read = detail(&e, "eval_money").await;
    assert_eq!((read["spent_usd"].as_f64(), read["budget_unknown"].as_bool()), (Some(0.0), Some(false)), "{read}");
    e.db.with_conn(|c| Ok(c.execute_batch("DROP TABLE spend_ledger")?)).unwrap();
    let lost = detail(&e, "eval_money").await;
    assert!(lost["spent_usd"].is_null() && lost["budget_usd"] == 2.0, "{lost}");
    e.db.with_conn(|c| Ok(c.execute("UPDATE eval_runs SET provenance_json = '{'", [])?)).unwrap();
    let damaged = detail(&e, "eval_money").await;
    assert_eq!(damaged["budget_unknown"], true, "{damaged}");
}

#[tokio::test]
async fn a_quote_copied_from_the_question_fails() {
    let grader = Grader::Evidence {
        answer: "9",
        source: "The store opens at 9 on Mondays.",
        question: "If the store opens at 9 on Mondays, what hour is that?",
        must_quote: &["9"],
    };
    let reply = |quote: &str| json!({ "answer": "9", "evidence": quote }).to_string();
    let v = verifier();
    let g = grade(&grader, &reply("store opens at 9 on Mondays"), &v).await;
    assert_eq!(g.outcome, Outcome::Failed);
    assert!(g.reason.contains("repeats the question"), "{}", g.reason);
    assert!(!super::grade::format_ok(&grader, &reply("store opens at 9 on Mondays")));
    assert_eq!(grade(&grader, &reply("The store opens at 9"), &v).await.outcome, Outcome::Passed);
}

#[tokio::test]
async fn ab_efficiency_route_is_owner_only() {
    use crate::principal::{Cap, DeviceScope, IssueAgent, IssueDevice};
    let e = env();
    let session = e.db.create_session("s", "local_only", "m", "llamacpp", "Auto", "Simple", "native").unwrap();
    let (agent, agent_token) = crate::principal::issue_agent(
        &e.db,
        &IssueAgent {
            agent_id: "ab-a1".into(),
            session_id: session.id.clone(),
            caps: vec![Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: Some(1),
        },
    )
    .unwrap();
    let (device, phone_token) = crate::principal::issue_device(
        &e.db,
        &IssueDevice { name: "ab-p".into(), scopes: vec![DeviceScope::ReadApprovals], ttl_days: None },
    )
    .unwrap();
    let uri = "/api/benchmark/runs/eval_ab_auth/ab-efficiency";
    for token in [&agent_token, &phone_token] {
        let (st, v) = call(&e.app, "GET", uri, token, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    }
    for who in [Principal::Agent(agent), Principal::Device(device)] {
        let bare = Router::new()
            .nest("/api", super::routes::routes())
            .layer(Extension(who))
            .with_state(e.state.clone());
        let (st, v) = call(&bare, "GET", uri, ROOT, None).await;
        assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    }
}

#[tokio::test]
async fn ab_efficiency_route_returns_404_for_unknown_run() {
    let e = env();
    let uri = "/api/benchmark/runs/does-not-exist/ab-efficiency?claimed_savings_pct=50";
    let (st, v) = call(&e.app, "GET", uri, ROOT, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{v}");
}

#[tokio::test]
async fn ab_efficiency_route_rejects_invalid_query_params() {
    let e = env();
    for query in [
        "",
        "claimed_savings_pct=0",
        "claimed_savings_pct=150",
        "claimed_savings_pct=50&max_drop_pp=-1",
        "claimed_savings_pct=NaN",
    ] {
        let uri = format!("/api/benchmark/runs/any-id/ab-efficiency?{query}");
        let (st, v) = call(&e.app, "GET", &uri, ROOT, None).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{query}: {v}");
    }
}

#[tokio::test]
async fn ab_efficiency_route_evaluates_stored_same_model_run() {
    let e = env();
    let run_id = "eval_ab_valid";
    let provenance = claim_record(1);
    store::insert_run(&e.db, run_id, 10, &provenance).unwrap();
    store::finish_run(&e.db, run_id, "done", None, 1500, &[]).unwrap();

    for i in 0..5 {
        let task_id = format!("t-{i}");
        let ta = store::Trial {
            format: store::TRIAL_FORMAT,
            arm: "A".into(),
            task_id: task_id.clone(),
            trial: 1,
            outcome: "passed".into(),
            input_tokens: 150,
            output_tokens: 50,
            cost_usd: 0.02,
            usage_reported: true,
            ..Default::default()
        };
        let tb = store::Trial {
            format: store::TRIAL_FORMAT,
            arm: "B".into(),
            task_id,
            trial: 1,
            outcome: "passed".into(),
            input_tokens: 75,
            output_tokens: 25,
            cost_usd: 0.01,
            usage_reported: true,
            ..Default::default()
        };
        store::insert_trial(&e.db, run_id, &ta, 1500).unwrap();
        store::insert_trial(&e.db, run_id, &tb, 1500).unwrap();
    }

    let (st, v) = call(
        &e.app,
        "GET",
        "/api/benchmark/runs/eval_ab_valid/ab-efficiency?claimed_savings_pct=50&max_drop_pp=5",
        ROOT,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["matched_tasks"], 5);
    assert_eq!(v["verdict"], "insufficient_tasks");
    assert_eq!(v["overall_token_savings_pct"].as_f64(), Some(50.0));
    assert_eq!(v["arm_a"]["total_tokens"], 1000);
    assert_eq!(v["arm_b"]["total_tokens"], 500);
    assert!((v["arm_a"]["cost_per_success_usd"].as_f64().unwrap() - 0.02).abs() < 1e-12);
    assert!((v["arm_b"]["cost_per_success_usd"].as_f64().unwrap() - 0.01).abs() < 1e-12);
    let digest = v["eval_digest"].as_str().unwrap();
    assert_eq!(digest.len(), 64, "{v}");
    assert!(digest.chars().all(|c| c.is_ascii_hexdigit()), "{digest}");
}

#[tokio::test]
async fn ab_efficiency_route_rejects_incomplete_runs() {
    let e = env();
    let provenance = json!({
        "suite": tasks::SUITE_NAME,
        "suite_version": tasks::SUITE_VERSION,
        "provider": "llamacpp",
        "model_id": "test-model",
        "arms": [
            { "label": "A", "model_id": "test-model" },
            { "label": "B", "model_id": "test-model" }
        ]
    });
    for (run_id, status) in [("eval_ab_cancelled", "cancelled"), ("eval_ab_stopped", "stopped_budget")] {
        store::insert_run(&e.db, run_id, 10, &provenance).unwrap();
        store::finish_run(&e.db, run_id, status, Some("stopped"), 100, &[]).unwrap();
        let (st, v) = call(
            &e.app,
            "GET",
            &format!("/api/benchmark/runs/{run_id}/ab-efficiency?claimed_savings_pct=50"),
            ROOT,
            None,
        )
        .await;
        assert_eq!(st, StatusCode::CONFLICT, "{status}: {v}");
        assert!(v["error"].as_str().unwrap_or("").contains(status), "{v}");
    }
}

/// A stored run whose arms differ only in the setting a claim is about.
fn claim_record(trials: u32) -> Value {
    json!({
        "suite": tasks::SUITE_NAME,
        "suite_version": tasks::SUITE_VERSION,
        "provider": "llamacpp",
        "model_id": "test-model",
        "endpoint_kind": "local",
        "trials": trials,
        "arms": [
            { "label": "A", "model_id": "test-model", "settings": { "tool_prompt": "off", "temperature": 0.2 } },
            { "label": "B", "model_id": "test-model", "settings": { "tool_prompt": "on", "temperature": 0.2 } }
        ]
    })
}

/// Stores a finished run with one trial per arm for each task, and checks the
/// claim on it. `outcome` and `reported` are those of arm B's trial.
async fn claim_on(record: &Value, b: &[(&str, bool)]) -> Value {
    let e = env();
    store::insert_run(&e.db, "eval_claim", 2, record).unwrap();
    for (i, (outcome, reported)) in b.iter().enumerate() {
        for (arm, outcome, reported, tokens) in [("A", "passed", true, 100), ("B", *outcome, *reported, 50)] {
            let t = store::Trial {
                format: store::TRIAL_FORMAT,
                arm: arm.into(),
                task_id: format!("t-{i}"),
                trial: 1,
                outcome: outcome.into(),
                input_tokens: tokens,
                usage_reported: reported,
                ..Default::default()
            };
            store::insert_trial(&e.db, "eval_claim", &t, 0).unwrap();
        }
    }
    store::finish_run(&e.db, "eval_claim", "done", None, 0, &[]).unwrap();
    let uri = "/api/benchmark/runs/eval_claim/ab-efficiency?claimed_savings_pct=50";
    let (st, v) = call(&e.app, "GET", uri, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

#[tokio::test]
async fn a_claim_gets_no_verdict_unless_only_the_claimed_setting_differs() {
    let mut other = claim_record(1);
    other["arms"][1]["settings"]["temperature"] = json!(0.8);
    let v = claim_on(&other, &[("passed", true)]).await;
    assert_eq!(v["verdict"], "cant_compare", "{v}");
    assert_eq!(v["differs"][0]["setting"], "temperature");
    assert_eq!(v["differs"][1]["setting"], "tool_prompt");
    assert!(v.get("arm_a").is_none(), "{v}");

    let mut same = claim_record(1);
    let mut reversed = claim_record(1);
    reversed["arms"][0]["settings"]["tool_prompt"] = json!("on");
    reversed["arms"][1]["settings"]["tool_prompt"] = json!("off");
    let v = claim_on(&reversed, &[("passed", true)]).await;
    assert_eq!(v["verdict"], "cant_compare", "{v}");

    same["arms"][1]["settings"]["tool_prompt"] = json!("off");
    same["arms"][1]["model_id"] = json!("another-model");
    let v = claim_on(&same, &[("passed", true)]).await;
    assert_eq!(v["verdict"], "cant_compare", "{v}");
    assert_eq!(v["differs"], json!([{ "setting": "model", "a": "test-model", "b": "another-model" }]));
}

#[tokio::test]
async fn a_claim_check_leaves_an_ungraded_task_out_of_both_arms() {
    let v = claim_on(&claim_record(1), &[("passed", true), ("error", true), ("not_graded", true)]).await;
    assert_eq!((&v["matched_tasks"], &v["left_out_tasks"]), (&json!(1), &json!(2)), "{v}");
    assert_eq!((&v["arm_a"]["total_tokens"], &v["arm_b"]["total_tokens"]), (&json!(100), &json!(50)));
    assert_eq!(v["paid"], false);

    let v = claim_on(&claim_record(1), &[("error", true)]).await;
    assert_eq!((&v["verdict"], &v["left_out_tasks"]), (&json!("no_verdict"), &json!(1)), "{v}");
    assert!(v.get("arm_a").is_none(), "{v}");

    // Fewer trials stored than the run asked for.
    let v = claim_on(&claim_record(3), &[("passed", true)]).await;
    assert_eq!((&v["verdict"], &v["left_out_tasks"]), (&json!("no_verdict"), &json!(1)), "{v}");
}

#[tokio::test]
async fn a_claim_gets_no_verdict_on_token_counts_that_are_upper_bounds() {
    let v = claim_on(&claim_record(1), &[("passed", false)]).await;
    assert_eq!((&v["verdict"], &v["upper_bound"]), (&json!("no_verdict"), &json!(true)), "{v}");
    assert_eq!(v["overall_token_savings_pct"], Value::Null);
    assert_eq!(v["token_savings_pct_ci_95"], Value::Null);
    assert!(v["reason"].as_str().unwrap().contains("upper bounds"), "{v}");
}

#[tokio::test]
async fn the_table_over_runs_is_owner_only() {
    use crate::principal::{Cap, IssueAgent};
    let e = env();
    let session = e.db.create_session("s", "local_only", "m", "llamacpp", "Auto", "Simple", "native").unwrap();
    let (agent, agent_token) = crate::principal::issue_agent(
        &e.db,
        &IssueAgent {
            agent_id: "table-a1".into(),
            session_id: session.id.clone(),
            caps: vec![Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: None,
            max_calls: None,
            max_depth: Some(1),
        },
    )
    .unwrap();
    let (st, v) = call(&e.app, "GET", "/api/benchmark/table", &agent_token, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
    let bare = Router::new()
        .nest("/api", super::routes::routes())
        .layer(Extension(Principal::Agent(agent)))
        .with_state(e.state.clone());
    let (st, v) = call(&bare, "GET", "/api/benchmark/table", ROOT, None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{v}");
}

fn table_trial(arm: &str, outcome: &str, usage_reported: bool) -> store::Trial {
    store::Trial {
        format: store::TRIAL_FORMAT,
        arm: arm.into(),
        task_id: "t-1".into(),
        trial: 1,
        outcome: outcome.into(),
        usage_reported,
        cost_usd: 0.5,
        ms: 20.0,
        ..Default::default()
    }
}

#[tokio::test]
async fn the_table_over_runs_shows_what_each_ended_run_stored() {
    let e = env();
    let provenance = json!({
        "suite": "s", "suite_version": 1, "suite_hash": "h", "grader_version": 2,
        "provider": "openai", "model_id": "m", "endpoint_kind": "third_party", "changed": "skill",
        "arms": [
            { "label": "A", "model_id": "m", "settings": { "skill": null } },
            { "label": "B", "model_id": "m", "settings": { "skill": "units" } }
        ]
    });
    store::insert_run(&e.db, "eval_ended", 2, &provenance).unwrap();
    store::insert_trial(&e.db, "eval_ended", &table_trial("A", "passed", true), 10).unwrap();
    store::insert_trial(&e.db, "eval_ended", &table_trial("B", "failed", false), 10).unwrap();
    store::finish_run(&e.db, "eval_ended", "done", None, 10, &[]).unwrap();
    // Marked as running, and nothing runs it; its record says nothing.
    store::insert_run(&e.db, "eval_cut_off", 2, &json!({})).unwrap();

    let (st, v) = call(&e.app, "GET", "/api/benchmark/table", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["more"], false);
    let runs = v["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 2, "{v}");
    let run = |id: &str| runs.iter().find(|r| r["id"] == id).unwrap();

    let ended = run("eval_ended");
    assert_eq!((&ended["status"], &ended["paid"]), (&json!("done"), &json!(true)));
    assert_eq!((&ended["suite_hash"], &ended["grader_version"]), (&json!("h"), &json!(2)));
    let (a, b) = (&ended["arms"][0], &ended["arms"][1]);
    assert_eq!((&a["solved"], &a["graded"], &a["median_ms"]), (&json!(1), &json!(1), &json!(20.0)));
    assert_eq!(a["cost_per_solved_usd"], 0.5);
    assert_eq!((&a["setting_recorded"], &a["setting"]), (&json!(true), &Value::Null));
    assert_eq!(b["setting"], "units");
    assert_eq!((&b["solved"], &b["cost_per_solved_usd"]), (&json!(0), &Value::Null));
    assert_eq!((&b["cost_upper_bound"], &b["usage_not_reported"]), (&json!(true), &json!(1)));

    let cut_off = run("eval_cut_off");
    assert_eq!((&cut_off["status"], &cut_off["paid"]), (&json!("interrupted"), &Value::Null));
    assert_eq!(cut_off["grader_version"], Value::Null);
    assert_eq!(cut_off["arms"][0]["setting_recorded"], false);
}

#[tokio::test]
async fn the_table_over_runs_stops_at_its_limit_and_says_so() {
    let e = env();
    let most = super::routes::TABLE_RUNS_MAX;
    for i in 0..most {
        store::insert_run(&e.db, &format!("eval_{i}"), 2, &json!({})).unwrap();
    }
    let (_, v) = call(&e.app, "GET", "/api/benchmark/table", ROOT, None).await;
    assert_eq!((v["runs"].as_array().unwrap().len(), &v["more"]), (most, &json!(false)));
    store::insert_run(&e.db, "eval_one_more", 2, &json!({})).unwrap();
    let (_, v) = call(&e.app, "GET", "/api/benchmark/table", ROOT, None).await;
    assert_eq!((v["runs"].as_array().unwrap().len(), &v["more"]), (most, &json!(true)));
}
