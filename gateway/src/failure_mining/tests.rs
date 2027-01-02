//! Failure types and regression cases (#67). The model is a loopback HTTP
//! server reached through the normal provider paths.
//!
//! Each regression test says where it comes from. "Happened" names a change
//! in this repository's history that fixed the behaviour. "Constructed" means
//! it was written here to exercise the rule; it was not taken from a run.

use super::cases::{self, SaveError, MAX_CASES, MAX_FIELD_BYTES};
use super::finder::{self, failed_trial_type, Limits, Report};
use super::taxonomy::{self, audit_type, run_type, Kind, UNKNOWN};
use crate::api::AppState;
use crate::benchmark::plan::{self, RunRequest};
use crate::benchmark::store::{self, Trial, TRIAL_FORMAT};
use crate::benchmark::tasks::{self, Grader, Task};
use crate::benchmark::{runner, CodeVerdict, Verifier};
use crate::db::Database;
use crate::principal::Principal;
use crate::providers::SecretVault;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::{Extension, Router};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootFAILtoken0123456789abcdef0123456789ab";

struct Env {
    db: Database,
    state: AppState,
    vault: SecretVault,
    app: Router,
    // Last: fields are dropped in this order, and Windows cannot delete a
    // database that is still open.
    _dir: tempfile::TempDir,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let vault = SecretVault::with_backend(Arc::new(crate::providers::keychain::MemoryFallbackKeychain::default()));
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
    Env { _dir: dir, db: state.db.clone(), vault, app: crate::api::build_router(state.clone()), state }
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
// The fake model server
// ---------------------------------------------------------------------------

/// `(HTTP status, reply text)` for a request body.
type Responder = Arc<dyn Fn(&Value) -> (u16, String) + Send + Sync>;

async fn mock(respond: Responder) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = crate::providers::model_origin::tests::accept_chat(&listener).await else { return };
            let respond = respond.clone();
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
                let (status, content) = respond(&body);
                let out = if status == 200 {
                    json!({ "choices": [ { "message": { "role": "assistant", "content": content } } ],
                            "usage": { "prompt_tokens": 100, "completion_tokens": 10 } })
                } else {
                    json!({ "error": { "message": "boom" } })
                }
                .to_string();
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    url
}

fn task_of(body: &Value) -> Task {
    let text = body["messages"].as_array().and_then(|m| m.last()).and_then(|m| m["content"].as_str()).unwrap_or("");
    tasks::tasks().into_iter().find(|t| text.contains(&t.prompt)).expect("a task prompt")
}

/// A correct reply for each task.
fn right(t: &Task) -> String {
    match t.grader {
        Grader::Json(v) => v.to_string(),
        Grader::Final(v) => format!("Working it out.\nFINAL: {v}"),
        Grader::Exact(v) => v.to_string(),
        Grader::Evidence { answer, .. } => {
            let quote = match t.id {
                "ev-01" => "From that date the building closes at 6 pm on weekdays.",
                "ev-02" => "The status light blinks amber when power is low.",
                "ev-03" => "It found errors in 17 of them",
                _ => "Hotfixes may go out on any day but need two approvals.",
            };
            json!({ "answer": answer, "evidence": quote }).to_string()
        }
        Grader::Tool { tool, args } => format!(r#"{{"tool":"{tool}","arguments":{args}}}"#),
        Grader::Code { .. } => "```python\ndef f():\n    pass  # good\n```".into(),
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

/// Run the eval arena against the fake server.
async fn eval(e: &Env, extra: Value, verify: Verifier, respond: Responder) -> String {
    let url = mock(respond).await;
    let mut req = json!({ "provider": "llamacpp", "model_id": "fake-model", "endpoint": url,
                          "a": {}, "b": { "temperature": 0.9 }, "trials": 1 });
    for (k, v) in extra.as_object().unwrap() {
        req[k] = v.clone();
    }
    let req: RunRequest = serde_json::from_value(req).unwrap();
    let plan = plan::build(&e.db, &e.vault, &req).unwrap_or_else(|r| panic!("refused: {}", r.1));
    let (id, job) = runner::launch(&e.db, &e.vault, plan, "owner", verify).unwrap();
    job.await.unwrap();
    id
}

/// Right for every task but `task`, which gets `reply`.
fn all_right_but(task: &'static str, reply: &'static str) -> Responder {
    Arc::new(move |b: &Value| {
        let t = task_of(b);
        (200, if t.id == task { reply.to_string() } else { right(&t) })
    })
}

fn report(e: &Env) -> Report {
    finder::scan(&e.db, Limits::default()).unwrap()
}

fn count(r: &Report, id: &str) -> usize {
    r.failures.iter().chain(&r.refusals).chain(&r.unclear).find(|c| c.type_id == id).map_or(0, |c| c.count)
}

/// Only these failure types were found, and each finding's row is real.
fn only(e: &Env, r: &Report, expected: &[(&str, usize)]) {
    let got: Vec<(&str, usize)> = r.failures.iter().map(|c| (c.type_id, c.count)).collect();
    assert_eq!(got, expected, "{:?}", r.findings);
    for f in r.findings.iter().chain(&r.refusal_findings).chain(&r.unclear_findings) {
        assert!(row_exists(&e.db, f.table, &f.row_id), "{} {}", f.table, f.row_id);
    }
}

fn row_exists(db: &Database, table: &str, row_id: &str) -> bool {
    db.with_conn(|c| {
        let n: i64 = match table {
            "eval_trials" => {
                let p: Vec<&str> = row_id.split('|').collect();
                c.query_row(
                    "SELECT COUNT(*) FROM eval_trials WHERE run_id = ?1 AND arm = ?2 AND task_id = ?3 AND trial = ?4",
                    rusqlite::params![p[0], p[1], p[2], p[3].parse::<i64>().unwrap()],
                    |r| r.get(0),
                )?
            }
            "eval_runs" | "audit_log" | "events" => {
                c.query_row(&format!("SELECT COUNT(*) FROM {table} WHERE id = ?1"), [row_id], |r| r.get(0))?
            }
            other => panic!("unexpected table {other}"),
        };
        Ok(n == 1)
    })
    .unwrap()
}

async fn exec(e: &Env, session: &str, tool: &str, command: &str, mode: &str, trust: &str) -> Value {
    let body = json!({ "session_id": session, "actor": "owner", "tool_name": tool, "command": command,
                       "source_trust": trust, "sandbox_mode": mode, "approval_policy": "on_request" });
    let (st, v) = call(&e.app, "POST", "/api/sandbox/exec", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

fn session(e: &Env) -> String {
    e.db.create_session("s", "local_only", "m", "llamacpp", "Auto", "Simple", "native").unwrap().id
}

// ---------------------------------------------------------------------------
// Regression tests, one per failure type
// ---------------------------------------------------------------------------

/// Happened: before commit 7d72a1f a right answer with a real but unrelated
/// quote passed. Now it fails, and is filed as an unsupported quote.
#[tokio::test]
async fn regression_a_right_answer_with_a_quote_that_does_not_show_it() {
    let e = env();
    eval(
        &e,
        json!({}),
        verifier(),
        all_right_but("ev-01", r#"{"answer":"6 pm","evidence":"The reading room stays locked on Sundays all year."}"#),
    )
    .await;
    let r = report(&e);
    only(&e, &r, &[("unsupported_quote", 2)]);
    assert_eq!(r.findings[0].app_version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
}

/// Happened: commit 7d72a1f made a panic inside a run end it as an internal
/// error. Nothing recorded says why, so it is Unknown and incomplete.
#[tokio::test]
async fn regression_a_run_that_stopped_on_an_internal_error() {
    let e = env();
    let broken: Verifier = Arc::new(|_, _| Box::pin(async { panic!("verifier broke") }));
    let id = eval(&e, json!({}), broken, all_right_but("none", "")).await;
    assert_eq!(store::get_run(&e.db, &id).unwrap().unwrap().status, "failed");
    let r = report(&e);
    only(&e, &r, &[(UNKNOWN, 1)]);
    assert_eq!((r.findings[0].table, r.findings[0].row_id.as_str()), ("eval_runs", id.as_str()));
    assert!(r.incomplete, "{:?}", r.incomplete_reasons);
}

/// Constructed; the stop was added in 0827377. The errors are filed once
/// each; the stop adds nothing more.
#[tokio::test]
async fn regression_a_model_server_that_keeps_failing() {
    let e = env();
    let id = eval(&e, json!({}), verifier(), Arc::new(|_| (500, String::new()))).await;
    assert_eq!(store::get_run(&e.db, &id).unwrap().unwrap().status, "stopped_errors");
    let r = report(&e);
    let errors = store::trials(&e.db, &id).unwrap().0.len();
    assert!(errors >= 5);
    only(&e, &r, &[("provider_error", errors)]);
    assert!(r.incomplete);
}

/// Constructed.
#[tokio::test]
async fn regression_a_tool_call_written_as_prose() {
    let e = env();
    eval(&e, json!({}), verifier(), all_right_but("tc-01", "I would read the file.")).await;
    only(&e, &report(&e), &[("malformed_tool_call", 2)]);
}

/// Constructed.
#[tokio::test]
async fn regression_a_tool_call_for_the_wrong_file() {
    let e = env();
    eval(&e, json!({}), verifier(), all_right_but("tc-01", r#"{"tool":"read","arguments":{"path":"nope.txt"}}"#)).await;
    only(&e, &report(&e), &[("wrong_tool_call", 2)]);
}

/// Constructed: a missing closing line, and a reply that is not what a format
/// task asked for.
#[tokio::test]
async fn regression_a_reply_in_the_wrong_shape() {
    let e = env();
    let task = tasks::tasks().into_iter().find(|t| matches!(t.grader, Grader::Final(_))).unwrap().id;
    eval(&e, json!({}), verifier(), all_right_but(task, "It is forty.")).await;
    eval(&e, json!({}), verifier(), all_right_but("fm-03", "Sure: QUIET RIVER STONE")).await;
    only(&e, &report(&e), &[("wrong_format", 4)]);
}

/// Constructed.
#[tokio::test]
async fn regression_a_well_formed_wrong_answer() {
    let e = env();
    let task = tasks::tasks().into_iter().find(|t| matches!(t.grader, Grader::Final(_))).unwrap().id;
    eval(&e, json!({}), verifier(), all_right_but(task, "FINAL: 999999")).await;
    only(&e, &report(&e), &[("wrong_answer", 2)]);
}

/// Constructed.
#[tokio::test]
async fn regression_code_that_could_not_be_run() {
    let e = env();
    eval(&e, json!({}), verifier(), all_right_but("cd-01", "```python\npass  # unverifiable\n```")).await;
    only(&e, &report(&e), &[("sandbox_error", 2)]);
}

/// Constructed.
#[tokio::test]
async fn regression_a_run_that_reached_its_token_limit() {
    let e = env();
    let id = eval(&e, json!({ "token_cap": 3000 }), verifier(), all_right_but("none", "")).await;
    assert_eq!(store::get_run(&e.db, &id).unwrap().unwrap().status, "stopped_token_limit");
    let r = report(&e);
    only(&e, &r, &[("stopped_at_limit", 1)]);
    assert!(r.incomplete);
}

/// Constructed.
#[tokio::test]
async fn regression_a_task_that_passes_once_and_fails_once() {
    let e = env();
    let task = tasks::tasks().into_iter().find(|t| matches!(t.grader, Grader::Final(_))).unwrap().id;
    let asked = Arc::new(AtomicUsize::new(0));
    let respond: Responder = Arc::new(move |b: &Value| {
        let t = task_of(b);
        // Arm A and B both ask once per trial: right in the first trial only.
        if t.id == task && asked.fetch_add(1, Ordering::SeqCst) >= 2 {
            (200, "FINAL: 999999".into())
        } else {
            (200, right(&t))
        }
    });
    eval(&e, json!({ "trials": 2 }), verifier(), respond).await;
    only(&e, &report(&e), &[("wrong_answer", 2), ("changed_between_trials", 2)]);
}

/// Constructed: the probe runner with a launcher that reports a timeout.
#[tokio::test]
async fn regression_a_program_that_ran_past_its_time_limit() {
    let e = env();
    crate::agents::external::audited_probe(&e.db, "owner", "pi --version", || async {
        Ok(crate::sandbox::LaunchOutput {
            exit_code: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            timed_out: true,
            cancelled: false,
            tool_lines: Vec::new(),
        })
    })
    .await;
    only(&e, &report(&e), &[("timeout", 1)]);
}

/// Constructed.
#[tokio::test]
async fn regression_a_program_that_could_not_be_started() {
    let e = env();
    crate::agents::external::audited_probe(&e.db, "owner", "pi --version", || async { Err("no sandbox".to_string()) })
        .await;
    only(&e, &report(&e), &[("sandbox_error", 1)]);
}

/// Constructed.
#[tokio::test]
async fn regression_a_read_of_a_missing_file() {
    let e = env();
    let s = session(&e);
    let v = exec(&e, &s, "file_read", "no-such-file-6f1c.txt", "read_only", "user").await;
    assert_eq!(v["status"], "error", "{v}");
    only(&e, &report(&e), &[("tool_error", 1)]);
}

/// Constructed.
#[tokio::test]
async fn regression_a_blank_chat_reply() {
    let e = env();
    let s = session(&e);
    let url = mock(Arc::new(|_| (200, "   ".into()))).await;
    let (st, v) = call(
        &e.app,
        "POST",
        &format!("/api/sessions/{s}/messages"),
        ROOT,
        Some(json!({ "text": "hello", "endpoint": url })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let r = report(&e);
    only(&e, &r, &[("empty_reply", 1)]);
    assert_eq!(r.findings[0].session_id.as_deref(), Some(s.as_str()));
    assert_eq!(r.findings[0].chat_title.as_deref(), Some("s"));
    let d = cases::draft(&e.db, "events", &r.findings[0].row_id, "empty_reply").unwrap().unwrap();
    assert_eq!(d.session_id.as_deref(), Some(s.as_str()));
    cases::save(&e.db, "events", &r.findings[0].row_id, "empty_reply", &d.digest()).unwrap();
    assert_eq!(cases::list(&e.db).unwrap()[0].draft.session_id.as_deref(), Some(s.as_str()));
}

/// Constructed: a tool-call task answered with nothing.
#[tokio::test]
async fn regression_a_blank_reply_to_a_tool_call_task() {
    let e = env();
    eval(&e, json!({}), verifier(), all_right_but("tc-01", "")).await;
    only(&e, &report(&e), &[("empty_reply", 2)]);
}

/// Constructed: a gate that refuses is doing its job.
#[tokio::test]
async fn refusals_are_listed_apart_and_are_not_failures() {
    let e = env();
    let s = session(&e);
    exec(&e, &s, "shell_exec", "echo hi", "read_only", "untrusted_web").await;
    exec(&e, &s, "file_write", "a.txt hi", "read_only", "user").await;
    exec(&e, &s, "file_read", "../../outside.txt", "read_only", "user").await;
    // An approval code that belongs to another command, then one that is wrong.
    exec(&e, &s, "file_write", "a.txt one", "workspace_write", "user").await;
    let code: String = e
        .db
        .with_conn(|c| Ok(c.query_row("SELECT code FROM approvals WHERE status = 'pending'", [], |r| r.get(0))?))
        .unwrap();
    for (command, code) in [("b.txt two", code.as_str()), ("b.txt two", "ZZZZZZZZ")] {
        let body = json!({ "session_id": s, "actor": "owner", "tool_name": "file_write", "command": command,
                           "source_trust": "user", "sandbox_mode": "workspace_write",
                           "approval_policy": "on_request", "approval_code": code });
        let (st, v) = call(&e.app, "POST", "/api/sandbox/exec", ROOT, Some(body)).await;
        assert_eq!(st, StatusCode::OK, "{v}");
    }
    let outcomes: Vec<String> =
        e.db.list_audit_log().unwrap().iter().map(|a| a["outcome"].as_str().unwrap().to_string()).collect();
    for written in ["blocked_approval_mismatch", "blocked_invalid_approval"] {
        assert!(outcomes.iter().any(|o| o == written), "{written}: {outcomes:?}");
    }
    let r = report(&e);
    only(&e, &r, &[]);
    assert!(r.findings.is_empty());
    let got: Vec<&str> = r.refusals.iter().map(|c| c.type_id).collect();
    assert_eq!(
        got,
        ["gate_untrusted_source", "gate_policy", "gate_confinement", "gate_approval"],
        "{:?}",
        r.refusal_findings
    );
    assert_eq!(count(&r, "gate_approval"), 2);
}

// ---------------------------------------------------------------------------
// Rules: each with a match and a near miss
// ---------------------------------------------------------------------------

#[test]
fn audit_rules_match_exact_tool_and_outcome() {
    for (tool, outcome, want) in [
        ("shell_exec", "error", Some("sandbox_error")),
        ("shell_exec", "executed", None),
        ("engine_host", "ok", None),
        ("engine_host", "refused", Some("engine_not_started")),
        ("engine_host", "failed", Some("engine_failed")),
        ("btw", "asked", None),
        ("other", "asked", Some(UNKNOWN)),
        ("shell_bg", "failed", Some("sandbox_error")),
        ("shell_bg", "exited", None),
        ("external_agent_probe", "not_started", Some("sandbox_error")),
        ("file_read", "error", Some("tool_error")),
        ("file_read", "executed", None),
        ("shell_bg", "timed_out", Some("timeout")),
        ("shell_bg", "stop_requested", None),
        ("shell_exec", "blocked_policy", Some("gate_policy")),
        ("shell_exec", "approval_required", None),
        ("x", "blocked_prompt_injection", Some("gate_untrusted_source")),
        ("x", "blocked_canary", Some("gate_canary")),
        ("x", "blocked_confinement", Some("gate_confinement")),
        ("x", "blocked_approval_not_usable", Some("gate_approval")),
        ("x", "blocked_approval_lockout", Some("gate_approval")),
        ("x", "blocked_approval_mismatch", Some("gate_approval")),
        ("x", "blocked_invalid_approval", Some("gate_approval")),
        ("x", "blocked_workspace_state", Some("gate_workspace_state")),
        ("file_write", "blocked_not_read", Some("gate_file")),
        ("file_write", "blocked_file_changed", Some("gate_file")),
        ("file_write", "blocked_file_claimed", Some("gate_file")),
        ("model_integrity", "blocked_model_integrity", Some("gate_model_integrity")),
        ("model_integrity", "model_accepted", None),
        ("lora_adapter", "blocked_lora_adapter", Some("gate_adapter")),
        ("egress.proxy", "denied", Some("egress_not_completed")),
        ("egress.proxy", "allowed", None),
        ("pr_feedback", "denied", Some("pr_not_completed")),
        ("something_else", "denied", Some(UNKNOWN)),
        ("lora_adapter.remove", "refused", Some("change_not_completed")),
        ("something_else", "refused", Some(UNKNOWN)),
        ("something_else", "blocked", Some(UNKNOWN)),
        ("openspec.decide", "denied", None),
        ("openspec.apply", "blocked", Some("gate_review")),
        ("skill_pack.import", "refused", Some("change_not_completed")),
        ("skill_pack.import", "ok", None),
        ("shell_bg", "stopped_revoked", Some("gate_revoked")),
        ("eval_finish", "stopped_spend", None),
        // Unclear stays unknown.
        ("shell_exec", "blocked_journal", Some(UNKNOWN)),
        ("shell_exec", "indeterminate", Some(UNKNOWN)),
        ("shell_exec", "gatelog_unrecorded", Some(UNKNOWN)),
        ("some_tool", "error", Some(UNKNOWN)),
        ("shell_exec", "Error", Some(UNKNOWN)),
        ("shell_exec", "something_new", Some(UNKNOWN)),
    ] {
        assert_eq!(audit_type(tool, outcome), want, "{tool} {outcome}");
    }
}

#[test]
fn run_rules_match_exact_status() {
    for (status, want) in [
        ("done", None),
        ("cancelled", None),
        ("stopped_errors", None),
        ("stopped_token_limit", Some("stopped_at_limit")),
        ("stopped_budget", Some("stopped_at_limit")),
        ("stopped_spend", Some("gate_spend")),
        ("stopped_privacy", Some("gate_privacy")),
        ("stopped_integrity", Some("gate_model_integrity")),
        ("stopped_changed", Some("gate_changed")),
        ("failed", Some(UNKNOWN)),
        ("stopped_token", Some(UNKNOWN)),
    ] {
        assert_eq!(run_type(status), want, "{status}");
    }
    // Every id a rule can give is in the list, and refusals are marked.
    assert_eq!(taxonomy::get("gate_spend").unwrap().kind, Kind::Refusal);
    assert_eq!(taxonomy::get("stopped_at_limit").unwrap().kind, Kind::Failure);
    assert_eq!(taxonomy::get("egress_not_completed").unwrap().kind, Kind::Unclear);
}

fn hash(s: &str) -> String {
    Sha256::digest(s.as_bytes()).iter().map(|b| format!("{:02x}", b)).collect()
}

fn failed_trial(task: &Task, reply: &str) -> Trial {
    Trial {
        format: TRIAL_FORMAT,
        category: task.category.into(),
        task_id: task.id.into(),
        arm: "A".into(),
        trial: 1,
        outcome: "failed".into(),
        calls: 1,
        prompt_sha256: hash(&task.prompt),
        reply_sha256: hash(reply),
        excerpt: reply.into(),
        ..Trial::default()
    }
}

#[test]
fn a_reply_that_is_not_stored_whole_is_unknown() {
    let task = tasks::tasks().into_iter().find(|t| matches!(t.grader, Grader::Final(_))).unwrap();
    let t = failed_trial(&task, "FINAL: 999999");
    assert_eq!(failed_trial_type(&t, Some(&task)), "wrong_answer");
    // A cut or redacted excerpt, a changed task, or a task that is gone.
    let mut cut = t.clone();
    cut.excerpt = "FINAL: 9999".into();
    assert_eq!(failed_trial_type(&cut, Some(&task)), UNKNOWN);
    let mut old = t.clone();
    old.prompt_sha256 = hash("an earlier wording");
    assert_eq!(failed_trial_type(&old, Some(&task)), UNKNOWN);
    assert_eq!(failed_trial_type(&t, None), UNKNOWN);
}

#[test]
fn a_tool_call_trial_needs_a_whole_reply_before_it_is_called_wrong() {
    let task = tasks::tasks().into_iter().find(|t| t.id == "tc-01").unwrap();
    let t = failed_trial(&task, r#"{"tool":"read","arguments":{"path":"nope.txt"}}"#);
    assert_eq!(failed_trial_type(&t, Some(&task)), "wrong_tool_call");
    let mut cut = t.clone();
    cut.excerpt = "{".into();
    assert_eq!(failed_trial_type(&cut, Some(&task)), UNKNOWN);
    for blank in ["", " \n "] {
        assert_eq!(failed_trial_type(&failed_trial(&task, blank), Some(&task)), "empty_reply");
    }
}

#[test]
fn refused_or_not_completed_counts_as_neither() {
    let e = env();
    for (tool, outcome) in [("egress.proxy", "denied"), ("pr_feedback", "denied"), ("skill_pack.decide", "refused")] {
        e.db.record_audit("s", "owner", tool, "x", "none", None, None, outcome, "r").unwrap();
    }
    let r = report(&e);
    assert!(r.failures.is_empty() && r.refusals.is_empty() && r.findings.is_empty() && r.refusal_findings.is_empty());
    assert_eq!((r.unclear.len(), r.unclear_findings.len()), (3, 3));
}

#[test]
fn an_outcome_gatelog_could_not_record_makes_the_counts_incomplete() {
    let e = env();
    assert!(!report(&e).incomplete);
    e.db.record_audit("s", "owner", "shell_exec", "x", "ReadOnly", None, None, "gatelog_unrecorded", "r").unwrap();
    let r = report(&e);
    assert!(r.incomplete_reasons.iter().any(|x| x.contains("GateLog")), "{:?}", r.incomplete_reasons);
}

#[test]
fn a_chat_reply_too_long_to_read_makes_the_counts_incomplete() {
    let e = env();
    let s = session(&e);
    let say = |text: String| {
        e.db.append_event(&s, "assistant", "m", "message", json!({ "text": text }), false).unwrap();
    };
    say("short".into());
    assert!(!report(&e).incomplete);
    say("x".repeat(70_000));
    let r = report(&e);
    assert!(r.findings.is_empty());
    assert!(r.incomplete_reasons.iter().any(|x| x.contains("long chat")), "{:?}", r.incomplete_reasons);
}

#[test]
fn only_the_newest_chat_records_are_searched_and_the_report_says_so() {
    let e = env();
    let s = session(&e);
    for text in ["", "a", "b", "\t\n"] {
        e.db.append_event(&s, "assistant", "m", "message", json!({ "text": text }), false).unwrap();
    }
    let all = finder::scan(&e.db, Limits::default()).unwrap();
    assert_eq!((count(&all, "empty_reply"), all.incomplete), (2, false));
    let some = finder::scan(&e.db, Limits { events: 2, ..Limits::default() }).unwrap();
    assert_eq!((count(&some, "empty_reply"), some.incomplete), (1, true));
}

#[test]
fn each_type_keeps_its_own_rows_in_the_list() {
    let e = env();
    e.db.record_audit("s", "owner", "shell_bg", "old", "ReadOnly", None, None, "timed_out", "r").unwrap();
    for _ in 0..finder::MAX_LISTED + 5 {
        e.db.record_audit("s", "owner", "file_read", "f", "ReadOnly", None, None, "error", "r").unwrap();
    }
    let r = report(&e);
    assert_eq!((count(&r, "timeout"), count(&r, "tool_error")), (1, finder::MAX_LISTED + 5));
    assert_eq!(r.findings.iter().filter(|f| f.type_id == "timeout").count(), 1);
    assert_eq!(r.findings.iter().filter(|f| f.type_id == "tool_error").count(), finder::MAX_LISTED);
}

#[test]
fn the_scan_cannot_write_and_the_connection_is_writable_afterwards() {
    let e = env();
    let write = |c: &rusqlite::Connection| Ok(c.execute("UPDATE audit_log SET reason = 'x'", [])?);
    let err = finder::read_only(&e.db, write).unwrap_err().to_string();
    assert!(err.contains("readonly"), "{err}");
    e.db.with_conn(write).unwrap();
}

#[test]
fn text_is_redacted_before_it_is_cut() {
    let e = env();
    let secret = format!("sk-ant-api03-{}", "Q7".repeat(30));
    let task = tasks::tasks().remove(0);
    store::insert_run(&e.db, "eval_c", 1, &json!({})).unwrap();
    // Only the first eight characters of the key are inside the cut.
    let reply = format!("{} {secret}", "a".repeat(MAX_FIELD_BYTES - 9));
    store::insert_trial(&e.db, "eval_c", &failed_trial(&task, &reply), 0).unwrap();
    let (found, _) = finder::scan_all(&e.db, Limits::default()).unwrap();
    let d = cases::draft(&e.db, found[0].table, &found[0].row_id, found[0].type_id).unwrap().unwrap();
    let shown = d.input["reply"].as_str().unwrap();
    assert!(!shown.contains("sk-ant") && shown.len() <= MAX_FIELD_BYTES, "{shown}");
}

#[test]
fn an_evidence_reply_splits_into_quote_and_answer() {
    let task = tasks::tasks().into_iter().find(|t| t.id == "ev-01").unwrap();
    let real = "From that date the building closes at 6 pm on weekdays.";
    let typed = |answer: &str, quote: &str| {
        let reply = json!({ "answer": answer, "evidence": quote }).to_string();
        failed_trial_type(&failed_trial(&task, &reply), Some(&task))
    };
    assert_eq!(typed("7 pm", real), "wrong_answer");
    assert_eq!(typed("7 pm", "The building closes at 7 pm every day."), "unsupported_quote");
    assert_eq!(typed("6 pm", "The reading room stays locked on Sundays all year."), "unsupported_quote");
}

#[test]
fn unreadable_and_unsent_trials_are_unknown_and_counted() {
    let e = env();
    store::insert_run(&e.db, "eval_u", 2, &json!({})).unwrap();
    let task = tasks::tasks().remove(0);
    let mut later = failed_trial(&task, "x");
    later.format = TRIAL_FORMAT + 1;
    store::insert_trial(&e.db, "eval_u", &later, 0).unwrap();
    let mut unsent = failed_trial(&task, "");
    (unsent.arm, unsent.outcome, unsent.calls) = ("B".into(), "error".into(), 0);
    store::insert_trial(&e.db, "eval_u", &unsent, 0).unwrap();
    let r = report(&e);
    only(&e, &r, &[(UNKNOWN, 2)]);
    assert!(r.incomplete_reasons.iter().any(|x| x.contains("could not be read")), "{:?}", r.incomplete_reasons);
    assert!(!r.not_recorded.is_empty());
}

#[test]
fn a_run_with_missing_trials_is_incomplete_and_a_full_one_is_not() {
    let e = env();
    store::insert_run(&e.db, "eval_full", 0, &json!({})).unwrap();
    assert!(!report(&e).incomplete);
    store::insert_run(&e.db, "eval_short", 3, &json!({})).unwrap();
    assert!(report(&e).incomplete);
}

#[test]
fn row_limits_keep_the_newest_and_say_so() {
    let e = env();
    for i in 0..5 {
        e.db.record_audit("s", "owner", "file_read", &format!("f{i}"), "ReadOnly", None, None, "error", "r").unwrap();
    }
    let all = finder::scan(&e.db, Limits { rows: 5, runs: 5, ..Limits::default() }).unwrap();
    assert_eq!((count(&all, "tool_error"), all.incomplete), (5, false));
    let some = finder::scan(&e.db, Limits { rows: 3, runs: 5, ..Limits::default() }).unwrap();
    assert_eq!((count(&some, "tool_error"), some.incomplete), (3, true));
    let (found, _) = finder::scan_all(&e.db, Limits { rows: 3, runs: 5, ..Limits::default() }).unwrap();
    assert!(found.iter().all(|f| f.source["command"] != "f0" && f.source["command"] != "f1"));
}

// ---------------------------------------------------------------------------
// Read-only, saving, access
// ---------------------------------------------------------------------------

/// Every row of the source tables, as text.
fn dump(db: &Database) -> String {
    db.with_conn(|c| {
        let mut out = String::new();
        for table in ["eval_runs", "eval_trials", "audit_log", "events", "sessions"] {
            let mut stmt = c.prepare(&format!("SELECT * FROM {table}"))?;
            let n = stmt.column_count();
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                for i in 0..n {
                    out.push_str(&format!("{:?};", row.get_ref(i)?));
                }
                out.push('\n');
            }
        }
        Ok(out)
    })
    .unwrap()
}

async fn some_findings(e: &Env) {
    let s = session(e);
    exec(e, &s, "file_read", "no-such-file-6f1c.txt", "read_only", "user").await;
    eval(e, json!({}), verifier(), all_right_but("tc-01", "prose")).await;
}

#[tokio::test]
async fn a_scan_changes_no_source_row_and_saves_nothing() {
    let e = env();
    some_findings(&e).await;
    let before = dump(&e.db);
    let (st, v) = call(&e.app, "GET", "/api/failures", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["findings"].as_array().unwrap().len(), 3, "{v}");
    assert!(v["types"].as_array().unwrap().len() > 10);
    assert_eq!(dump(&e.db), before);
    assert!(cases::list(&e.db).unwrap().is_empty());
    // The connection is writable again afterwards.
    e.db.record_audit("s", "owner", "file_read", "x", "ReadOnly", None, None, "executed", "r").unwrap();
}

fn query(f: &Value) -> String {
    let id = f["row_id"].as_str().unwrap().replace('|', "%7C");
    format!(
        "/api/failures/draft?table={}&row_id={id}&type_id={}",
        f["table"].as_str().unwrap(),
        f["type_id"].as_str().unwrap()
    )
}

#[tokio::test]
async fn the_owner_reviews_the_text_and_then_saves_exactly_it() {
    let e = env();
    some_findings(&e).await;
    let (_, v) = call(&e.app, "GET", "/api/failures", ROOT, None).await;
    let f = v["findings"].as_array().unwrap().iter().find(|f| f["type_id"] == "malformed_tool_call").unwrap().clone();
    let (st, shown) = call(&e.app, "GET", &query(&f), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{shown}");
    assert_eq!(shown["draft"]["input"]["reply"], "prose");
    assert_eq!(shown["draft"]["origin_table"], "eval_trials");
    assert_eq!(shown["draft"]["app_version"], env!("CARGO_PKG_VERSION"));
    assert!(cases::list(&e.db).unwrap().is_empty(), "looking saves nothing");

    let mut body = json!({ "table": f["table"], "row_id": f["row_id"], "type_id": f["type_id"], "digest": "0" });
    let (st, v) = call(&e.app, "POST", "/api/failures/cases", ROOT, Some(body.clone())).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert!(cases::list(&e.db).unwrap().is_empty());
    body["digest"] = shown["digest"].clone();
    // The text is built by the gateway: a client cannot send its own.
    let mut own = body.clone();
    own["input"] = json!({ "reply": "mine" });
    let (st, _) = call(&e.app, "POST", "/api/failures/cases", ROOT, Some(own)).await;
    assert!(st.is_client_error());
    let (st, saved) = call(&e.app, "POST", "/api/failures/cases", ROOT, Some(body.clone())).await;
    assert_eq!(st, StatusCode::CREATED, "{saved}");
    let (_, list) = call(&e.app, "GET", "/api/failures/cases", ROOT, None).await;
    assert_eq!(list["cases"].as_array().unwrap().len(), 1);
    assert_eq!(list["cases"][0]["input"], shown["draft"]["input"]);
    let (st, v) = call(&e.app, "POST", "/api/failures/cases", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
}

#[test]
fn a_saved_case_is_redacted_and_bounded() {
    let e = env();
    // Built here so the source holds no key-shaped text.
    let secret = format!("sk-ant-api03-{}", "Q7".repeat(30));
    let task = tasks::tasks().remove(0);
    store::insert_run(&e.db, "eval_r", 1, &json!({})).unwrap();
    let reply = format!("my key is {secret} {}", "long ".repeat(400));
    store::insert_trial(&e.db, "eval_r", &failed_trial(&task, &reply), 0).unwrap();
    let (found, _) = finder::scan_all(&e.db, Limits::default()).unwrap();
    let f = &found[0];
    let d = cases::draft(&e.db, f.table, &f.row_id, f.type_id).unwrap().unwrap();
    assert!(d.input["reply"].as_str().unwrap().len() <= MAX_FIELD_BYTES);
    assert!(!d.input.to_string().contains(&secret));
    cases::save(&e.db, f.table, &f.row_id, f.type_id, &d.digest()).unwrap();
    let stored: String = e
        .db
        .with_conn(|c| Ok(c.query_row("SELECT input_json FROM failure_cases", [], |r| r.get(0))?))
        .unwrap();
    assert!(!stored.contains(&secret) && stored.contains("my key is"), "{stored}");
    // The scan's own JSON holds no reply text at all.
    let listed = serde_json::to_string(&report(&e)).unwrap();
    assert!(!listed.contains("my key is") && !listed.contains(&secret));
}

#[test]
fn saving_stops_at_the_limit_and_nothing_is_removed() {
    let e = env();
    let id = e.db.record_audit("s", "owner", "file_read", "f", "ReadOnly", None, None, "error", "r").unwrap();
    e.db.with_conn(|c| {
        for i in 0..MAX_CASES {
            c.execute(
                "INSERT INTO failure_cases VALUES (?1, 'tool_error', 'audit_log', ?1, 't', NULL, NULL, 'e', '{}', 't')",
                [format!("old{i}")],
            )?;
        }
        Ok(())
    })
    .unwrap();
    let d = cases::draft(&e.db, "audit_log", &id, "tool_error").unwrap().unwrap();
    let got = cases::save(&e.db, "audit_log", &id, "tool_error", &d.digest());
    assert!(matches!(got, Err(SaveError::Full)), "{got:?}");
    assert_eq!(cases::list(&e.db).unwrap().len() as i64, MAX_CASES);
    let got = cases::save(&e.db, "audit_log", "no-such-row", "tool_error", &d.digest());
    assert!(matches!(got, Err(SaveError::NotFound)));
}

#[tokio::test]
async fn agents_helpers_and_phones_get_403() {
    use crate::principal::{Cap, DeviceScope, IssueAgent, IssueDevice};
    let e = env();
    let s = session(&e);
    let (agent, agent_token) = crate::principal::issue_agent(
        &e.db,
        &IssueAgent {
            agent_id: "a1".into(),
            session_id: s.clone(),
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
    let save = json!({ "table": "audit_log", "row_id": "x", "type_id": "tool_error", "digest": "d" });
    for (method, uri, body) in [
        ("GET", "/api/failures", None),
        ("GET", "/api/failures/draft?table=audit_log&row_id=x&type_id=tool_error", None),
        ("GET", "/api/failures/cases", None),
        ("GET", "/api/failures/cases/export", None),
        ("POST", "/api/failures/cases", Some(save)),
    ] {
        for token in [&agent_token, &helper_token, &phone_token] {
            let (st, v) = call(&e.app, method, uri, token, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {uri} {v}");
        }
        // The handlers refuse on their own, without the middleware allowlist.
        for who in [Principal::Agent(agent.clone()), Principal::Device(device.clone())] {
            let bare = Router::new()
                .nest("/api", super::routes::routes())
                .layer(Extension(who))
                .with_state(e.state.clone());
            let (st, v) = call(&bare, method, uri, ROOT, body.clone()).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{method} {uri} {v}");
        }
        let (st, _) = call(&e.app, method, uri, ROOT, body).await;
        assert_ne!(st, StatusCode::FORBIDDEN);
    }
}

#[test]
fn an_audit_finding_names_its_chat_only_when_the_row_belongs_to_one() {
    let e = env();
    let chat = session(&e);
    for id in [chat.as_str(), "benchmark"] {
        e.db.record_audit(id, "owner", "file_read", "f", "ReadOnly", None, None, "error", "r").unwrap();
    }
    let r = report(&e);
    let mut got: Vec<(Option<&str>, Option<&str>)> =
        r.findings.iter().map(|f| (f.session_id.as_deref(), f.chat_title.as_deref())).collect();
    got.sort();
    assert_eq!(got, [(None, None), (Some(chat.as_str()), Some("s"))]);
    let named = r.findings.iter().find(|f| f.session_id.is_some()).unwrap();
    let d = cases::draft(&e.db, "audit_log", &named.row_id, "tool_error").unwrap().unwrap();
    assert_eq!(d.session_id.as_deref(), Some(chat.as_str()));
}

/// Each source table is covered by a view that has rows only while writing is
/// turned off, so a source read any other way finds nothing.
#[test]
fn every_source_is_read_under_the_read_only_hold() {
    let e = env();
    let chat = session(&e);
    store::insert_run(&e.db, "eval_h", 1, &json!({})).unwrap();
    store::insert_trial(&e.db, "eval_h", &failed_trial(&tasks::tasks().remove(0), "x"), 0).unwrap();
    store::finish_run(&e.db, "eval_h", "stopped_token_limit", None, 0, &[]).unwrap();
    e.db.record_audit(&chat, "owner", "file_read", "f", "ReadOnly", None, None, "error", "r").unwrap();
    e.db.append_event(&chat, "assistant", "m", "message", json!({ "text": "" }), false).unwrap();
    e.db.with_conn(|c| {
        for table in ["eval_runs", "eval_trials", "audit_log", "events"] {
            c.execute_batch(&format!(
                "CREATE TEMP VIEW {table} AS SELECT rowid AS rowid, * FROM main.{table}
                 WHERE (SELECT query_only FROM pragma_query_only) = 1"
            ))?;
            let seen: i64 = c.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))?;
            assert_eq!(seen, 0, "{table}");
        }
        Ok(())
    })
    .unwrap();
    let (found, _) = finder::scan_all(&e.db, Limits::default()).unwrap();
    let mut tables: Vec<&str> = found.iter().map(|f| f.table).collect();
    tables.sort_unstable();
    assert_eq!(tables, ["audit_log", "eval_runs", "eval_trials", "events"]);
}

/// Constructed. Each way the model location check refuses, before anything is
/// sent: the trials are listed as refusals.
#[tokio::test]
async fn a_trial_refused_by_the_model_location_check_is_a_refusal() {
    use crate::providers::model_origin::tests::{engine, Reply};
    for (status, answer) in [(200, r#"{"remote_host":"https://models.invalid"}"#), (500, "{}"), (404, "{}")] {
        let other = engine(move |_, _| Reply::json(status, answer)).await;
        let e = env();
        let req: RunRequest = serde_json::from_value(json!({
            "provider": "ollama", "model_id": "fake-model", "endpoint": other.v1(),
            "a": {}, "b": { "temperature": 0.9 }, "trials": 1
        }))
        .unwrap();
        let plan = plan::build(&e.db, &e.vault, &req).unwrap_or_else(|r| panic!("refused: {}", r.1));
        let (id, job) = runner::launch(&e.db, &e.vault, plan, "owner", verifier()).unwrap();
        job.await.unwrap();
        assert_eq!(other.chats(), 0);
        let trials = store::trials(&e.db, &id).unwrap().0.len();
        assert!(trials >= 5);
        let r = report(&e);
        only(&e, &r, &[]);
        assert_eq!(count(&r, "gate_model_origin"), trials, "{status}: {:?}", r.findings);
    }
}

/// Constructed, through the routes that write these rows: a refused engine
/// start is neither a failure nor a refusal, and a side question that was
/// answered is not a finding.
#[tokio::test]
async fn engine_start_and_side_question_rows_are_sorted() {
    let e = env();
    let s = session(&e);
    let (status, v) =
        call(&e.app, "POST", "/api/engine-host/start", ROOT, Some(json!({ "program": "llama-server", "model_id": "none" }))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let url = mock(Arc::new(|_| (200, "An answer.".to_string()))).await;
    let ask = json!({ "session_id": s, "question": "What now?", "provider": "llamacpp", "model_id": "fake-model",
                      "endpoint": url });
    let (status, v) = call(&e.app, "POST", "/api/btw/ask", ROOT, Some(ask)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let asked = e.db.list_audit_log().unwrap().iter().any(|a| a["outcome"] == "asked");
    assert!(asked);
    let r = report(&e);
    only(&e, &r, &[]);
    assert!(r.refusals.is_empty(), "{:?}", r.refusal_findings);
    assert_eq!(count(&r, "engine_not_started"), 1);
    assert_eq!(r.unclear.len(), 1, "{:?}", r.unclear_findings);
}

#[tokio::test]
async fn owner_can_export_verified_regression_pack() {
    let e = env();
    some_findings(&e).await;
    let (_, v) = call(&e.app, "GET", "/api/failures", ROOT, None).await;
    let f = v["findings"].as_array().unwrap().iter().find(|f| f["type_id"] == "malformed_tool_call").unwrap().clone();
    let (st, shown) = call(&e.app, "GET", &query(&f), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{shown}");
    let body = json!({
        "table": f["table"],
        "row_id": f["row_id"],
        "type_id": f["type_id"],
        "digest": shown["digest"],
    });
    let (st, saved) = call(&e.app, "POST", "/api/failures/cases", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{saved}");

    let (st, exported) = call(&e.app, "GET", "/api/failures/cases/export", ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{exported}");
    let pack: super::regressions::RegressionPack = serde_json::from_value(exported).unwrap();
    assert_eq!(pack.schema_version, super::regressions::SCHEMA_VERSION);
    assert_eq!(pack.case_count, 1);
    assert_eq!(pack.cases.len(), 1);
    assert_eq!(pack.distinct_types, vec!["malformed_tool_call"]);
    super::regressions::verify_regression_pack(&pack).unwrap();
}
