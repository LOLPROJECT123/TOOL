//! Which benchmark runs are listed for a skill version (#41). The runs are
//! written straight into the database: no model is asked and nothing is sent.

use crate::api::AppState;
use crate::benchmark::routes::runs_using_skill;
use crate::benchmark::store::{self, Trial, TRIAL_FORMAT};
use crate::db::Database;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use rusqlite::params;
use serde_json::{json, Value};
use std::process::Command;
use std::sync::{Arc, RwLock};
use tower::ServiceExt;

const ROOT: &str = "rootSKILLEVALtoken0123456789abcdef012345";

struct Env {
    db: Database,
    app: Router,
    dir: tempfile::TempDir,
}

fn env() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = crate::config::GatewayConfig::default();
    cfg.data_dir = dir.path().to_path_buf();
    cfg.db_path = dir.path().join("harness.db");
    cfg.auth_token = ROOT.into();
    let state = AppState {
        db: Database::open(&cfg.db_path).unwrap(),
        durable: crate::durable::DurableStore::open(&cfg.db_path).unwrap(),
        superbot: crate::superbot::SuperBotStore::open(&cfg.db_path).unwrap(),
        collab: crate::workspace_collab::CollabStore::open(&cfg.db_path).unwrap(),
        inbox: crate::inbox::InboxState::open(&cfg.db_path, ROOT).unwrap(),
        config: cfg,
        // Never the computer's real keychain.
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
        ecosystem: crate::local_engines::EcosystemState::default(),
        bg_procs: crate::sandbox::lifecycle::BgProcessManager::new(),
    };
    let db = state.db.clone();
    Env { db, app: crate::api::build_router(state), dir }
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

/// What a run stored for an arm that sent this skill text.
fn skill(name: &str, version: &str, sha: &str) -> Value {
    json!({ "name": name, "version_id": version, "content_sha256": sha })
}

/// A run as the runner stores it: arm A without a skill, arm B with `b`.
/// `end` is the final status; `None` leaves it as a run that never ended.
fn run(e: &Env, id: &str, b: Value, end: Option<&str>) {
    let provenance = json!({
        "provider": "llamacpp", "model_id": "fake-model", "endpoint_kind": "local", "changed": "skill",
        "trials": 1,
        "arms": [
            { "label": "A", "model_id": "fake-model", "skill": null },
            { "label": "B", "model_id": "fake-model", "skill": b },
        ],
    });
    store::insert_run(&e.db, id, 4, &provenance).unwrap();
    for (arm, task, outcome) in
        [("A", "t1", "failed"), ("A", "t2", "failed"), ("B", "t1", "passed"), ("B", "t2", "failed")]
    {
        let trial = Trial {
            format: TRIAL_FORMAT,
            arm: arm.into(),
            task_id: task.into(),
            outcome: outcome.into(),
            usage_reported: true,
            ..Trial::default()
        };
        store::insert_trial(&e.db, id, &trial, 10).unwrap();
    }
    if let Some(status) = end {
        store::finish_run(&e.db, id, status, None, 10, &[]).unwrap();
    }
}

fn listed(e: &Env) -> Value {
    runs_using_skill(&e.db, "tidy", "v1", "sha-one").unwrap()
}

fn ids(v: &Value) -> Vec<&str> {
    v["runs"].as_array().unwrap().iter().map(|r| r["id"].as_str().unwrap()).collect()
}

#[test]
fn only_runs_that_sent_exactly_this_text_are_listed() {
    let e = env();
    run(&e, "same", skill("tidy", "v1", "sha-one"), Some("done"));
    // Another id that holds this one, so the record is read and then left out.
    run(&e, "other-version", skill("tidy", "v10", "sha-one"), Some("done"));
    run(&e, "other-text", skill("tidy", "v1", "sha-two"), Some("done"));
    run(&e, "other-skill", skill("neat", "v1", "sha-one"), Some("done"));
    run(&e, "no-skill", Value::Null, Some("done"));
    let out = listed(&e);
    assert_eq!(ids(&out), ["same"], "{out}");
    assert_eq!(out["unreadable"], 0);
    assert_eq!(out["more"], false);
    let r = &out["runs"][0];
    assert_eq!((r["status"].as_str(), r["tasks"].as_i64(), r["trials"].as_i64()), (Some("done"), Some(2), Some(1)));
    assert_eq!(r["listed"], true);
    assert_eq!(r["changed"], "skill");
    assert_eq!(r["arms"][0]["this_version"], false);
    assert_eq!(r["arms"][1]["this_version"], true);
    assert_eq!((r["arms"][0]["solved"].as_i64(), r["arms"][0]["graded"].as_i64()), (Some(0), Some(2)));
    assert_eq!((r["arms"][1]["solved"].as_i64(), r["arms"][1]["graded"].as_i64()), (Some(1), Some(2)));
    assert!(r["comparison"].as_str().unwrap().starts_with("Too few tasks"), "{r}");
}

#[test]
fn a_run_that_did_not_finish_is_named_and_has_no_result() {
    let e = env();
    run(&e, "stopped", skill("tidy", "v1", "sha-one"), Some("stopped_token_limit"));
    run(&e, "failed", skill("tidy", "v1", "sha-one"), Some("failed"));
    // Stored as running, and nothing is running it.
    run(&e, "left", skill("tidy", "v1", "sha-one"), None);
    let out = listed(&e);
    let status: Vec<(&str, &str)> = out["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["id"].as_str().unwrap(), r["status"].as_str().unwrap()))
        .collect();
    assert_eq!(status, [("left", "interrupted"), ("failed", "failed"), ("stopped", "stopped_token_limit")]);
    for r in out["runs"].as_array().unwrap() {
        assert!(r.get("comparison").is_none(), "{r}");
        for arm in r["arms"].as_array().unwrap() {
            assert!(arm.get("solved").is_none() && arm.get("graded").is_none(), "{r}");
        }
    }
}

#[test]
fn a_record_that_cannot_be_read_is_counted_not_dropped() {
    let e = env();
    run(&e, "broken", skill("tidy", "v1", "sha-one"), Some("done"));
    e.db.with_conn(|c| {
        c.execute("UPDATE eval_runs SET provenance_json = ?1", params!["{ \"version_id\": \"v1\""])?;
        Ok(())
    })
    .unwrap();
    let out = listed(&e);
    assert!(ids(&out).is_empty(), "{out}");
    assert_eq!(out["unreadable"], 1);
}

#[test]
fn a_long_list_says_there_is_more() {
    let e = env();
    for n in 0..=crate::benchmark::routes::SKILL_RUNS_MAX {
        run(&e, &format!("r{n}"), skill("tidy", "v1", "sha-one"), Some("done"));
    }
    let out = listed(&e);
    assert_eq!(out["runs"].as_array().unwrap().len(), crate::benchmark::routes::SKILL_RUNS_MAX);
    assert_eq!(out["more"], true);
    // The benchmark page lists the newest 20 only.
    assert_eq!(out["runs"][19]["listed"], true);
    assert_eq!(out["runs"][20]["listed"], false);
}

#[test]
fn an_older_run_is_found_behind_many_that_only_name_the_version() {
    let e = env();
    run(&e, "old", skill("tidy", "v1", "sha-one"), Some("done"));
    // More than are read at a time, none of them with this text.
    for n in 0..70 {
        run(&e, &format!("n{n}"), skill("tidy", "v1", "sha-two"), Some("done"));
    }
    let out = listed(&e);
    assert_eq!(ids(&out), ["old"], "{out}");
    assert_eq!(out["more"], false);
}

fn git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.autocrlf=false", "-c", "commit.gpgsign=false", "-c", "core.hooksPath=no-hooks"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@invalid")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@invalid")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Import a skill the owner wrote and return its version record.
async fn imported(e: &Env) -> Value {
    let repo = e.dir.path().join("workspace").join("r");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    std::fs::write(repo.join("SKILL.md"), "---\nname: tidy\ndescription: Does a test thing.\n---\nBe tidy.\n").unwrap();
    git(&repo, &["add", "SKILL.md"]);
    git(&repo, &["commit", "-q", "-m", "c"]);
    let commit = git(&repo, &["rev-parse", "HEAD"]);
    let body = json!({ "repo_path": "r", "commit": commit, "path": "", "own_work": true });
    let (st, v) = call(&e.app, "POST", "/api/skill-packs/import", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    let uri = format!("/api/skill-packs/versions/{}", v["version_id"].as_str().unwrap());
    let (st, v) = call(&e.app, "GET", &uri, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

#[tokio::test]
async fn the_owner_reads_the_runs_of_a_version_and_nobody_else_does() {
    let e = env();
    let v = imported(&e).await;
    let (id, sha) = (v["id"].as_str().unwrap(), v["content_sha256"].as_str().unwrap());
    let uri = format!("/api/skill-packs/versions/{id}/benchmark-runs");

    let (st, out) = call(&e.app, "GET", &uri, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(out, json!({ "runs": [], "unreadable": 0, "more": false }));

    run(&e, "mine", skill("tidy", id, sha), Some("done"));
    let (st, out) = call(&e.app, "GET", &uri, ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{out}");
    assert_eq!(ids(&out), ["mine"], "{out}");

    let (st, out) = call(&e.app, "GET", "/api/skill-packs/versions/nope/benchmark-runs", ROOT, None).await;
    assert_eq!(st, StatusCode::NOT_FOUND, "{out}");

    let sid = e.db.create_session("c", "local_only", "qwen3", "ollama", "Auto", "Standard", "native").unwrap().id;
    let body = json!({ "agent_id": "coder", "session_id": sid, "caps": ["tools.call"] });
    let (st, a) = call(&e.app, "POST", "/api/principals/agents", ROOT, Some(body)).await;
    assert_eq!(st, StatusCode::CREATED, "{a}");
    let (st, out) = call(&e.app, "GET", &uri, a["token"].as_str().unwrap(), None).await;
    assert_eq!(st, StatusCode::FORBIDDEN, "{out}");
}
