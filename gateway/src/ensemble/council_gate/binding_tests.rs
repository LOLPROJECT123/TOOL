//! A review that did not say yes counts when the change is applied.

use super::tests::*;
use super::*;
use crate::principal::{Cap, IssueAgent};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

const NO: &str = r#"{"score":20,"critical_blockers":[],"rationale":"no"}"#;

/// An approved change in a local chat, ready to be applied.
async fn ready(e: &Env, id: &str) -> String {
    let session = chat(e, "local_only");
    let sha = change(e, &session, id, "Change", "Plain text.").await;
    approve(e, id, &sha).await;
    sha
}

async fn reviewed(e: &Env, id: &str, engine: &Engine) -> String {
    let (status, out) = review(e, json!({ "openspec_change_id": id, "reviewers": all(engine) })).await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    out["review_id"].as_str().unwrap().to_string()
}

async fn reviews(e: &Env, id: &str) -> Vec<Value> {
    let (status, out) = call(&e.app, "GET", &format!("/api/council/sessions?openspec_change_id={id}"), ROOT, None).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    out["reviews"].as_array().unwrap().clone()
}

async fn state_of(e: &Env, id: &str) -> Value {
    let (_, out) = call(&e.app, "GET", &format!("/api/openspec/changes/{id}"), ROOT, None).await;
    json!([out["change"]["state"], out["approval_status"]])
}

/// Audit rows of one tool: outcome and reason.
fn audit_rows(e: &Env, tool: &str) -> Vec<(String, String)> {
    e.state
        .db
        .with_conn(|c| {
            let mut stmt = c.prepare("SELECT outcome, reason FROM audit_log WHERE tool_name = ?1 ORDER BY rowid")?;
            let rows = stmt.query_map(params![tool], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap()
}

/// A review of `id` whose first reviewer is held. Returns its request task.
async fn held_review(e: &Env, id: &str, hold: &Arc<Semaphore>) -> (tokio::task::JoinHandle<(StatusCode, Value)>, Engine) {
    let slow = engine(Script { hold: Some(hold.clone()), ..Script::default() }).await;
    let body = json!({ "openspec_change_id": id, "reviewers": all(&slow) });
    let app = e.app.clone();
    let asking = tokio::spawn(async move { call(&app, "POST", "/api/council/sessions", ROOT, Some(body)).await });
    for _ in 0..1_000 {
        if slow.hits() == 1 {
            return (asking, slow);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("the first reviewer was not asked");
}

#[tokio::test]
async fn a_review_that_did_not_approve_binds_until_the_owner_goes_past_it() {
    let e = env();
    let no = engine(says(NO)).await;
    ready(&e, "bound").await;
    let first = reviewed(&e, "bound", &no).await;
    let second = reviewed(&e, "bound", &no).await;
    assert_eq!(reviews(&e, "bound").await[0]["review_id"], second.as_str());

    let (status, out) = apply(&e, "bound", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out.to_string().contains("did not approve"), "{out}");
    assert_eq!(state_of(&e, "bound").await, json!(["proposed", "approved"]));

    // Only the newest one can be gone past, and not together with another id.
    let (status, out) = apply(&e, "bound", json!({ "apply_despite_review": first })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    let (status, _) = apply(&e, "bound", json!({ "apply_despite_review": second, "council_review_id": second })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = apply(&e, "bound", json!({ "apply_despite_review": " " })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let agent_chat = chat(&e, "local_only");
    let (_p, agent) = crate::principal::issue_agent(
        &e.state.db,
        &IssueAgent {
            agent_id: "a1".into(),
            session_id: agent_chat,
            caps: vec![Cap::ToolsCall],
            max_sandbox_mode: None,
            ttl_minutes: Some(30),
            max_calls: None,
            max_depth: None,
        },
    )
    .unwrap();
    let uri = "/api/openspec/changes/bound/apply";
    let (status, _) = call(&e.app, "POST", uri, &agent, Some(json!({ "apply_despite_review": second }))).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&e.app, "GET", "/api/council/sessions?openspec_change_id=bound", &agent, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, out) = apply(&e, "bound", json!({ "apply_despite_review": second })).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let applied = audit_rows(&e, "openspec.apply").pop().unwrap();
    assert_eq!(applied.0, "applied");
    assert!(applied.1.contains(&format!("applied despite council review {second} (not_approved)")), "{applied:?}");
}

#[tokio::test]
async fn an_approving_review_is_named_in_the_apply_audit_and_rows_are_kept_of_asking_and_using() {
    let e = env();
    let ok = engine(Script::default()).await;
    let sha = ready(&e, "fine").await;
    let rid = reviewed(&e, "fine", &ok).await;
    assert_eq!(reviews(&e, "fine").await[0]["status"], "approved");
    let (status, out) = apply(&e, "fine", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let applied = audit_rows(&e, "openspec.apply").pop().unwrap();
    assert!(applied.1.contains(&format!("council review {rid} approved it")), "{applied:?}");
    let asked: Vec<String> = audit_rows(&e, "council.review").into_iter().map(|r| r.0).collect();
    assert_eq!(asked, ["started", "approved"]);

    let (status, out) = consume(&e, &rid, json!({ "submission_sha256": sha, "openspec_change_id": "fine" })).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    assert_eq!(audit_rows(&e, "council.consume").len(), 1);
}

#[tokio::test]
async fn a_running_review_binds_and_outlives_a_lost_connection() {
    let e = env();
    ready(&e, "slow").await;
    let hold = Arc::new(Semaphore::new(0));
    let (asking, slow) = held_review(&e, "slow", &hold).await;
    assert_eq!(reviews(&e, "slow").await[0]["status"], "running");
    let (status, out) = apply(&e, "slow", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out.to_string().contains("still running"), "{out}");

    // The page goes away; the review goes on.
    asking.abort();
    hold.add_permits(3);
    for _ in 0..1_000 {
        if reviews(&e, "slow").await[0]["status"] != "running" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(reviews(&e, "slow").await[0]["status"], "approved");
    assert_eq!(slow.hits(), 3);
    let (status, out) = apply(&e, "slow", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{out}");
}

#[tokio::test]
async fn a_stopped_review_sends_nothing_more_and_binds() {
    let e = env();
    ready(&e, "halt").await;
    let hold = Arc::new(Semaphore::new(0));
    let (asking, slow) = held_review(&e, "halt", &hold).await;
    let rid = reviews(&e, "halt").await[0]["review_id"].as_str().unwrap().to_string();

    let (status, out) = call(&e.app, "POST", &format!("/api/council/sessions/{rid}/stop"), ROOT, None).await;
    assert_eq!((status, out["state"].clone()), (StatusCode::OK, json!("stopped")), "{out}");
    let (status, done) = asking.await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{done}");
    assert_eq!(done["status"], "stopped", "{done}");
    assert_eq!(done["approved"], false, "{done}");
    assert!(done["votes"][0]["tokens_used"].is_null(), "{done}");
    assert_eq!(done["votes"][1]["cost_label"], "not sent", "{done}");
    assert_eq!(slow.hits(), 1);

    let (status, out) = apply(&e, "halt", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out.to_string().contains("was stopped"), "{out}");
    let (_, out) = call(&e.app, "POST", &format!("/api/council/sessions/{rid}/stop"), ROOT, None).await;
    assert_eq!(out["state"], "stopped");
    let (status, _) = call(&e.app, "POST", "/api/council/sessions/none/stop", ROOT, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn a_review_left_running_by_an_earlier_gateway_is_interrupted_at_start_only() {
    let e = env();
    let sha = ready(&e, "left").await;
    let ok = engine(Script::default()).await;
    let rid = reviewed(&e, "left", &ok).await;
    // As a gateway that ended mid-review leaves it.
    e.state
        .db
        .with_conn(|c| {
            c.execute("UPDATE council_sessions SET status = 'running', approved = 0 WHERE review_id = ?1", params![rid])?;
            Ok(())
        })
        .unwrap();
    // Opening the database and building the routes leave it alone.
    let again = Database::open(&e.state.config.db_path).unwrap();
    let _routes = crate::api::build_router(e.state.clone());
    assert_eq!(reviews(&e, "left").await[0]["status"], "running");

    mark_interrupted_at_start(&again);
    let listed = reviews(&e, "left").await;
    assert_eq!((listed[0]["status"].clone(), listed[0]["submission_sha256"].clone()), (json!("interrupted"), json!(sha)));
    let (status, out) = apply(&e, "left", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{out}");
    assert!(out.to_string().contains("unknown"), "{out}");
}

#[tokio::test]
async fn a_review_another_gateway_marked_is_still_saved() {
    let e = env();
    ready(&e, "both").await;
    let hold = Arc::new(Semaphore::new(0));
    let (asking, _slow) = held_review(&e, "both", &hold).await;
    // A second gateway on this data folder starts while the review runs.
    mark_interrupted_at_start(&e.state.db);
    assert_eq!(reviews(&e, "both").await[0]["status"], "interrupted");
    hold.add_permits(3);
    let (status, out) = asking.await.unwrap();
    assert_eq!(status, StatusCode::CREATED, "{out}");
    assert_eq!(out["status"], "approved", "{out}");
    // Said for a change: a result that does not approve leaves the step past it.
    assert_eq!(out["notes"][0], CHANGE_NOTE);
    let listed = reviews(&e, "both").await;
    assert_eq!((listed[0]["status"].clone(), listed[0]["votes"].as_array().unwrap().len()), (json!("approved"), 3));
}

#[tokio::test]
async fn a_result_whose_row_is_gone_is_not_answered_as_saved() {
    let e = env();
    ready(&e, "gone").await;
    let hold = Arc::new(Semaphore::new(0));
    let (asking, _slow) = held_review(&e, "gone", &hold).await;
    e.state.db.with_conn(|c| Ok(c.execute("DELETE FROM council_sessions", [])?)).unwrap();
    hold.add_permits(3);
    let (status, out) = asking.await.unwrap();
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{out}");
    let votes: i64 = e.state.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM council_votes", [], |r| r.get(0))?)).unwrap();
    assert_eq!(votes, 0);
}

#[tokio::test]
async fn a_stop_between_two_reviewers_sends_nothing_more() {
    let e = env();
    ready(&e, "between").await;
    let db = e.state.db.clone();
    // It lands once the first reviewer has the text, and lets that reply through.
    let stop = Arc::new(move || {
        let id: String = db
            .with_conn(|c| Ok(c.query_row("SELECT review_id FROM council_sessions WHERE status = 'running'", [], |r| r.get(0))?))
            .unwrap();
        store::stop_unheard(&id);
    });
    let first = engine(Script { on_chat: Some(stop), ..Script::default() }).await;
    let second = engine(Script::default()).await;
    let reviewers = json!([local("m1", &first), local("m2", &second), local("m3", &second)]);
    let (status, out) = review(&e, json!({ "openspec_change_id": "between", "reviewers": reviewers })).await;
    assert_eq!(status, StatusCode::CREATED, "{out}");
    assert_eq!(out["status"], "stopped", "{out}");
    assert_eq!(out["votes"][0]["score"], 90, "{out}");
    assert_eq!(out["votes"][1]["cost_label"], "not sent", "{out}");
    assert_eq!(second.hits(), 0);
}

#[tokio::test]
async fn a_running_row_of_another_gateway_cannot_be_stopped_from_here() {
    let e = env();
    ready(&e, "other").await;
    let ok = engine(Script::default()).await;
    let rid = reviewed(&e, "other", &ok).await;
    e.state
        .db
        .with_conn(|c| Ok(c.execute("UPDATE council_sessions SET status = 'running' WHERE review_id = ?1", params![rid])?))
        .unwrap();
    let (status, out) = call(&e.app, "POST", &format!("/api/council/sessions/{rid}/stop"), ROOT, None).await;
    assert_eq!((status, out["state"].clone()), (StatusCode::OK, json!("not_here")), "{out}");
}

#[tokio::test]
async fn an_earlier_no_of_the_same_text_is_in_the_apply_audit_and_the_clock_does_not_order_reviews() {
    let e = env();
    let no = engine(says(NO)).await;
    let ok = engine(Script::default()).await;
    ready(&e, "twice").await;
    let first = reviewed(&e, "twice", &no).await;
    // As if the clock was set back after the first one.
    e.state
        .db
        .with_conn(|c| Ok(c.execute("UPDATE council_sessions SET created_at = created_at + 100000 WHERE review_id = ?1", params![first])?))
        .unwrap();
    let second = reviewed(&e, "twice", &ok).await;
    assert_eq!(reviews(&e, "twice").await[0]["review_id"], second.as_str());
    let (status, out) = apply(&e, "twice", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let applied = audit_rows(&e, "openspec.apply").pop().unwrap();
    assert!(applied.1.contains("after one of the same text that did not"), "{applied:?}");
}

/// The routes without the sign-in middleware: each handler's own owner check.
#[tokio::test]
async fn each_review_and_apply_handler_refuses_an_agent_by_itself() {
    use crate::principal::{AgentPrincipal, Principal};
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;
    let e = env();
    let routes: Router = routes().merge(crate::workspace_collab::openspec::routes()).with_state(e.state.clone());
    for (method, uri) in [
        ("POST", "/council/sessions"),
        ("GET", "/council/sessions?openspec_change_id=x"),
        ("GET", "/council/sessions/x"),
        ("POST", "/council/sessions/x/consume"),
        ("POST", "/council/sessions/x/stop"),
        ("POST", "/openspec/changes/x/apply"),
    ] {
        let mut req = Request::builder().method(method).uri(uri).body(Body::empty()).unwrap();
        req.extensions_mut().insert(Principal::Agent(AgentPrincipal {
            id: "p".into(),
            agent_id: "a".into(),
            session_id: "s".into(),
            caps: vec![],
            max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
            expires_at: i64::MAX,
            lineage: Default::default(),
        }));
        let status = routes.clone().oneshot(req).await.unwrap().status();
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
    }
}

#[tokio::test]
async fn a_review_that_sent_nothing_leaves_no_row() {
    let e = env();
    let ok = engine(Script::default()).await;
    ready(&e, "big").await;
    let folder = e.state.config.data_dir.join("workspace/openspec/changes/big");
    std::fs::write(folder.join("proposal.md"), "word ".repeat(8_000)).unwrap();
    let (status, out) = review(&e, json!({ "openspec_change_id": "big", "reviewers": all(&ok) })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{out}");
    assert!(reviews(&e, "big").await.is_empty());
}

#[tokio::test]
async fn pruning_keeps_what_still_binds_an_open_change() {
    let e = env();
    let ok = engine(Script::default()).await;
    ready(&e, "open-one").await;
    ready(&e, "done-one").await;
    let old = reviewed(&e, "open-one", &ok).await;
    let binding = reviewed(&e, "open-one", &ok).await;
    let finished = reviewed(&e, "done-one", &ok).await;
    let (status, out) = apply(&e, "done-one", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{out}");
    let (_, out) = review(&e, json!({ "submission": "fn a() {}", "reviewers": all(&ok) })).await;
    let newest = out["review_id"].as_str().unwrap().to_string();

    let kept: Vec<String> = e
        .state
        .db
        .with_conn(|c| {
            store::prune(c, 1)?;
            let mut stmt = c.prepare("SELECT review_id FROM council_sessions ORDER BY rowid")?;
            let rows = stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    assert_eq!(kept, [binding, newest], "{old} {finished}");
    let votes: i64 = e.state.db.with_conn(|c| Ok(c.query_row("SELECT COUNT(*) FROM council_votes", [], |r| r.get(0))?)).unwrap();
    assert_eq!(votes, 6);
}
