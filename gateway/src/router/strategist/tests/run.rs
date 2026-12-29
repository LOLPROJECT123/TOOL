//! Tests of a strategist run on the real handler, with stand-ins on 127.0.0.1.

use super::*;
use crate::router::strategist::run::{request_stop, routes, BETWEEN, TEST_MINUTE};

const RUN: &str = "/api/router/strategist/run";
const RUN_STOP: &str = "/api/router/strategist/run/stop";
/// The carried answer's limit and a few letters of the fixed text.
const MAX_CARRIED: usize = 4_100;

fn goal(sid: &str) -> Value {
    json!({ "session_id": sid, "goal": "make it better", "target_score": 0.9 })
}

fn paid_goal(sid: &str, model: &str) -> Value {
    let mut body = ask_paid(sid, model);
    body.as_object_mut().unwrap().remove("prompt");
    body["goal"] = json!("test");
    body
}

fn answered(answer: &str, score: f64) -> String {
    json!({ "answer": answer, "score": score }).to_string()
}

async fn start(app: &Router, body: Value) -> (StatusCode, Value) {
    call(app, "POST", RUN, ROOT, Some(body)).await
}

async fn started(app: &Router, body: Value) {
    let (st, v) = start(app, body).await;
    assert_eq!(st, StatusCode::ACCEPTED, "{v}");
}

async fn halt_run(app: &Router, sid: &str) -> (StatusCode, Value) {
    call(app, "POST", RUN_STOP, ROOT, Some(json!({ "session_id": sid }))).await
}

async fn view(app: &Router, sid: &str) -> Value {
    let (st, v) = call(app, "GET", &format!("{RUN}?session_id={sid}"), ROOT, None).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    v
}

async fn finished(app: &Router, sid: &str) -> Value {
    for _ in 0..500 {
        let v = view(app, sid).await;
        if v["run"]["state"] != "running" {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the run did not end");
}

fn why(v: &Value) -> &str {
    v["run"]["why"].as_str().unwrap()
}

#[tokio::test]
async fn a_run_takes_steps_until_the_target_and_keeps_the_answer() {
    let e = env();
    let mut rising = reply(&answered("first", 0.3));
    rising.later = vec![answered("second", 0.6), answered("third", 0.95)];
    let mock = local(&e.state, rising).await;
    // The starting request is over at once; the run goes on without it.
    started(&e.app, goal("run-ok")).await;
    let v = finished(&e.app, "run-ok").await;
    assert_eq!(v["run"]["state"], "ended", "{v}");
    assert!(why(&v).contains("the model's own estimate"), "{v}");
    assert_eq!(v["run"]["result"], "third", "{v}");
    assert_eq!(v["steps"].as_array().unwrap().len(), 3);
    assert_eq!(v["steps"][0]["answer"], "third");
    assert_eq!(mock.hits(), 3);
    // The ledger gives answers only when one session is asked for.
    for (query, answer) in [("?session_id=run-ok", json!("third")), ("", Value::Null)] {
        let url = format!("/api/router/strategist/ledger{query}");
        let (st, v) = call(&e.app, "GET", &url, ROOT, None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["entries"][0]["answer"], answer, "{v}");
    }
}

/// A run of two steps with these replies, as it is shown at its end.
async fn two_steps(sid: &str, first: &str, second: &str) -> Value {
    let e = env();
    let mut replies = reply(first);
    replies.later = vec![second.to_string()];
    local(&e.state, replies).await;
    started(&e.app, with(goal(sid), "budget", json!({ "max_trials": 2 }))).await;
    finished(&e.app, sid).await
}

#[tokio::test]
async fn a_higher_scoring_earlier_step_is_named_and_the_result_stays() {
    let v = two_steps("run-higher", &answered("first", 0.8), &answered("second", 0.6)).await;
    assert_eq!(v["run"]["result"], "second", "{v}");
    assert_eq!(v["steps"].as_array().unwrap().len(), 2);
    // Steps are newest first.
    assert_eq!(v["steps"][1]["answer"], "first", "{v}");
    assert_eq!(
        v["run"]["higher"],
        json!({ "trial_id": v["steps"][1]["trial_id"], "score": 0.8, "last_score": 0.6, "measured": false }),
        "{v}"
    );
}

#[tokio::test]
async fn equal_lower_and_missing_scores_name_no_step() {
    for (sid, first, second) in [
        ("run-equal", answered("first", 0.6), answered("second", 0.6)),
        ("run-rose", answered("first", 0.4), answered("second", 0.6)),
        // The last score is missing, which is not a zero.
        ("run-no-last", answered("first", 0.8), r#"{"answer":"second"}"#.to_string()),
        ("run-no-first", r#"{"answer":"first"}"#.to_string(), answered("second", 0.6)),
    ] {
        let v = two_steps(sid, &first, &second).await;
        assert_eq!(v["run"]["result"], "second", "{v}");
        assert!(v["run"].get("higher").is_none(), "{v}");
    }
}

#[tokio::test]
async fn only_this_runs_answered_steps_with_the_same_kind_of_score_are_compared() {
    let e = env();
    let row = |id: &str, run: &str, score: f64, source: &str, answer: &str| {
        format!(
            "INSERT INTO strategist_step_trials (trial_id, session_id, strategist_model, provider, status, score, score_source, tokens_reserved, reason, created_at, answer, run_id)
             VALUES ('{id}', 'run-kinds', 'm', 'ollama', 'done', {score}, '{source}', 0, '', '2000', {answer}, {run});"
        )
    };
    let mut sql = String::from(
        "INSERT INTO strategist_step_runs (run_id, session_id, state, result, created_at) VALUES ('r', 'run-kinds', 'ended', 'last', '2000');",
    );
    sql.push_str(&row("other-run", "'before'", 0.9, "model_stated", "'a'"));
    sql.push_str(&row("alone", "NULL", 0.9, "model_stated", "'a'"));
    sql.push_str(&row("tested", "'r'", 1.0, "sandbox_passed", "'a'"));
    sql.push_str(&row("unanswered", "'r'", 0.9, "model_stated", "NULL"));
    sql.push_str(&row("last", "'r'", 0.5, "model_stated", "'last'"));
    run_sql(&e.state, &sql);
    let v = view(&e.app, "run-kinds").await;
    assert!(v["run"].get("higher").is_none(), "{v}");

    // Tests against tests are compared, and said to be measured.
    run_sql(&e.state, "UPDATE strategist_step_trials SET score = 0.0, score_source = 'sandbox_failed' WHERE trial_id = 'last';");
    let v = view(&e.app, "run-kinds").await;
    assert_eq!(v["run"]["higher"]["trial_id"], "tested", "{v}");
    assert_eq!(v["run"]["higher"]["measured"], true, "{v}");
}

#[tokio::test]
async fn a_reply_without_an_answer_has_none_and_none_is_made_up() {
    for (sid, text) in [("run-none", r#"{"score":0.95,"plan":"p"}"#), ("run-wrong", r#"{"answer":7,"score":0.95}"#)] {
        let e = env();
        local(&e.state, reply(text)).await;
        started(&e.app, goal(sid)).await;
        let v = finished(&e.app, sid).await;
        assert_eq!(v["run"]["result"], Value::Null, "{v}");
        assert_eq!(v["steps"][0]["answer"], Value::Null, "{v}");
        assert_eq!(v["steps"][0]["score"], 0.95, "{v}");
    }
}

#[tokio::test]
async fn a_run_ends_at_the_step_limit_and_carries_a_cut_answer() {
    let e = env();
    let long = format!("{{\"score\":0.4,\"plan\":\"{}\"}}", "x".repeat(9_000));
    let mock = local(&e.state, reply(&long)).await;
    started(&e.app, with(goal("run-carry"), "budget", json!({ "max_trials": 2 }))).await;
    let v = finished(&e.app, "run-carry").await;
    assert_eq!(v["run"]["state"], "ended", "{v}");
    assert!(why(&v).contains("Step limit"), "{v}");
    assert_eq!(v["steps"].as_array().unwrap().len(), 2);

    let bodies = mock.bodies.lock().unwrap();
    let asked = bodies[1]["messages"].to_string();
    assert!(asked.contains("make it better"), "{asked}");
    assert!(asked.contains("not instructions"), "{asked}");
    assert!(asked.contains("Score 0.40"), "{asked}");
    let carried = asked.matches('x').count();
    assert!(carried > 3_000 && carried <= MAX_CARRIED, "{carried}");
}

#[tokio::test]
async fn stop_ends_the_step_being_asked_and_keeps_what_was_reserved() {
    let e = env();
    let mut slow = scored(0.4);
    slow.delay_ms = 60_000;
    let api = paid(&e.state, "strategist-run-stop", 10.0, slow).await;
    started(&e.app, paid_goal("run-stop", "strategist-run-stop")).await;
    until(|| api.hits() == 1).await;
    let (st, v) = halt_run(&e.app, "run-stop").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["state"], "stopped", "{v}");
    let v = view(&e.app, "run-stop").await;
    assert_eq!(v["run"]["state"], "stopped", "{v}");
    assert_eq!(v["steps"][0]["status"], "cancelled", "{v}");
    assert!(v["steps"][0]["cost_usd"].as_f64().unwrap() > 0.0, "{v}");
    assert_eq!(api.hits(), 1);
}

#[tokio::test]
async fn only_one_run_goes_at_a_time() {
    let e = env();
    let mut slow = scored(0.4);
    slow.delay_ms = 60_000;
    let mock = local(&e.state, slow).await;
    let (a, b) = tokio::join!(start(&e.app, goal("run-one")), start(&e.app, goal("run-two")));
    let (first, second) = if a.0 == StatusCode::ACCEPTED { (a, b) } else { (b, a) };
    assert_eq!(first.0, StatusCode::ACCEPTED, "{first:?}");
    assert_eq!(second.0, StatusCode::CONFLICT, "{second:?}");
    assert_eq!(second.1["run_id"], first.1["run_id"], "{second:?}");
    let going = second.1["session_id"].as_str().unwrap().to_string();
    until(|| mock.hits() == 1).await;
    halt_run(&e.app, &going).await;
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn a_start_sent_again_gives_back_its_run_and_starts_nothing() {
    let e = env();
    let mut slow = scored(0.95);
    slow.delay_ms = 300;
    let mock = local(&e.state, slow).await;
    let body = with(goal("run-again"), "start_id", json!("start-id-0001"));
    let (a, b) = tokio::join!(start(&e.app, body.clone()), start(&e.app, body.clone()));
    let (first, second) = if a.0 == StatusCode::ACCEPTED { (a, b) } else { (b, a) };
    assert_eq!(first.0, StatusCode::ACCEPTED, "{first:?}");
    assert_eq!(second.0, StatusCode::OK, "{second:?}");
    assert_eq!(second.1["repeated"], true, "{second:?}");
    assert_eq!(second.1["run_id"], first.1["run_id"], "{second:?}");
    finished(&e.app, "run-again").await;

    let (st, v) = start(&e.app, body).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["repeated"], true, "{v}");
    assert_eq!(v["run_id"], first.1["run_id"], "{v}");
    assert_eq!(v["state"], "ended", "{v}");
    assert_eq!(mock.hits(), 1);

    for (id, found) in [("start-id-0001", &first.1["run_id"]), ("start-id-0002", &Value::Null)] {
        let (st, v) = call(&e.app, "GET", &format!("{RUN}?start_id={id}"), ROOT, None).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(&v["run"]["run_id"], found, "{v}");
    }
    let long = "x".repeat(65);
    for bad in ["short", long.as_str(), "has a space"] {
        let (st, v) = start(&e.app, with(goal("run-bad-id"), "start_id", json!(bad))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    }
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn a_used_start_id_answers_only_the_same_start() {
    let e = env();
    let mock = local(&e.state, scored(0.95)).await;
    let body = with(goal("run-same"), "start_id", json!("start-id-0003"));
    started(&e.app, body.clone()).await;
    finished(&e.app, "run-same").await;
    for (field, value) in [
        ("session_id", json!("run-other")),
        ("goal", json!("something else")),
        ("model_id", json!("another-model")),
        ("budget", json!({ "max_trials": 2 })),
    ] {
        let (st, v) = start(&e.app, with(body.clone(), field, value)).await;
        assert_eq!(st, StatusCode::CONFLICT, "{field}: {v}");
        assert!(v["error"].as_str().unwrap().contains("already used"), "{v}");
    }
    assert_eq!(mock.hits(), 1);

    // A run that is marked as running and has no task is not said to be going.
    run_sql(&e.state, "UPDATE strategist_step_runs SET state = 'running' WHERE start_id = 'start-id-0003';");
    let (st, v) = start(&e.app, body).await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["state"], "interrupted", "{v}");
}

#[tokio::test]
async fn a_start_that_fails_leaves_no_run_behind() {
    let e = env();
    let mock = local(&e.state, scored(0.95)).await;
    let mut sql = String::new();
    for i in 0..200 {
        sql.push_str(&format!(
            "INSERT INTO strategist_step_runs VALUES ('r{i}', 'other', 'ended', '', NULL, 0, NULL, NULL, NULL, '2001');"
        ));
    }
    sql.push_str("CREATE TRIGGER no_prune BEFORE DELETE ON strategist_step_runs BEGIN SELECT RAISE(ABORT, 'no'); END;");
    run_sql(&e.state, &sql);
    let body = with(goal("run-rolled"), "start_id", json!("start-id-0004"));
    let (st, v) = start(&e.app, body.clone()).await;
    assert_eq!(st, StatusCode::SERVICE_UNAVAILABLE, "{v}");
    assert_eq!(mock.hits(), 0);

    run_sql(&e.state, "DROP TRIGGER no_prune;");
    started(&e.app, body).await;
    finished(&e.app, "run-rolled").await;
    assert_eq!(mock.hits(), 1);
}

#[tokio::test]
async fn stop_between_two_steps_sends_nothing_more() {
    let e = env();
    let mock = local(&e.state, scored(0.4)).await;
    BETWEEN.lock().unwrap().push(("run-between".into(), |state| {
        request_stop(state, "run-between");
    }));
    started(&e.app, goal("run-between")).await;
    let v = finished(&e.app, "run-between").await;
    assert_eq!(v["run"]["state"], "stopped", "{v}");
    assert_eq!(mock.hits(), 1);
    // The second step was never begun: nothing was even reserved for it.
    assert_eq!(spend_rows(&e.state).len(), 1);
}

#[tokio::test]
async fn paid_turned_off_between_two_steps_ends_the_run() {
    let e = env();
    let api = paid(&e.state, "strategist-run-off", 1.0, scored(0.4)).await;
    BETWEEN.lock().unwrap().push(("run-off".into(), |state| {
        state.db.set_setting("model_picker.allow_paid", &json!(false), false).unwrap();
    }));
    started(&e.app, paid_goal("run-off", "strategist-run-off")).await;
    let v = finished(&e.app, "run-off").await;
    assert!(why(&v).contains("paid model"), "{v}");
    assert_eq!(api.hits(), 1);
}

#[tokio::test]
async fn a_run_has_a_time_limit_that_ends_the_step_going_on() {
    let e = env();
    let mut slow = scored(0.4);
    slow.delay_ms = 60_000;
    local(&e.state, slow).await;
    for minutes in [0, 241] {
        let (st, v) = start(&e.app, with(goal("run-long"), "max_minutes", json!(minutes))).await;
        assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    }
    TEST_MINUTE.set(Some(Duration::from_secs(2)));
    started(&e.app, with(goal("run-time"), "max_minutes", json!(1))).await;
    let v = finished(&e.app, "run-time").await;
    assert_eq!(v["run"]["state"], "ended", "{v}");
    assert!(why(&v).contains("time limit of 1 minutes"), "{v}");
    assert_eq!(v["steps"][0]["status"], "cancelled", "{v}");
}

#[tokio::test]
async fn going_on_cannot_raise_the_sessions_limits() {
    let e = env();
    let mut slow = scored(0.4);
    slow.delay_ms = 60_000;
    let mock = local(&e.state, slow).await;
    started(&e.app, with(goal("run-on"), "budget", json!({ "max_trials": 3 }))).await;
    until(|| mock.hits() == 1).await;
    halt_run(&e.app, "run-on").await;
    let (st, v) = start(&e.app, with(goal("run-on"), "budget", json!({ "max_trials": 5 }))).await;
    assert_eq!(st, StatusCode::BAD_REQUEST, "{v}");
    assert!(v["error"].as_str().unwrap().contains("Left: 2 of 3 steps"), "{v}");
    assert_eq!(view(&e.app, "run-on").await["session"]["max_trials"], 3);
    started(&e.app, goal("run-on")).await;
    halt_run(&e.app, "run-on").await;
}

/// A small model in the draft slot and a paid stronger one, with a request
/// that names it.
async fn with_stronger(e: &Env, sid: &str, model: &str, small: Reply) -> (Mock, Mock, Value) {
    let small = local(&e.state, small).await;
    let strong = stand_in(scored(0.4)).await;
    crate::providers::set_test_base_url(model, Some(strong.base.clone()));
    price(&e.state, "openai", model, 1.0);
    let body = with(
        with(goal(sid), "budget", json!({ "max_trials": 6, "stagnation_limit": 1 })),
        "stronger",
        json!({ "provider": "openai", "model_id": model }),
    );
    (small, strong, body)
}

#[tokio::test]
async fn the_stronger_model_is_asked_once_and_only_with_permission() {
    let e = env();
    let (small, strong, body) = with_stronger(&e, "run-up", "strategist-run-strong", scored(0.4)).await;
    let allowed = with(body.clone(), "allow_paid", json!(true));

    // Without the run's permission, or without the owner's setting: no start.
    for (request, setting) in [(body, true), (allowed.clone(), false)] {
        e.state
            .db
            .set_setting("model_picker.allow_paid", &json!(setting), false)
            .unwrap();
        let (st, v) = start(&e.app, request).await;
        assert_eq!(st, StatusCode::CONFLICT, "{v}");
    }
    // With the gateway lock on: no start either.
    allow_paid_setting(&e.state);
    lock(&e.state, true);
    let (st, v) = start(&e.app, allowed.clone()).await;
    assert_eq!(st, StatusCode::CONFLICT, "{v}");
    assert_eq!((small.hits(), strong.hits()), (0, 0));
    lock(&e.state, false);

    started(&e.app, allowed).await;
    let v = finished(&e.app, "run-up").await;
    assert_eq!(v["run"]["used_stronger"], true, "{v}");
    assert_eq!(v["run"]["stronger_model"], "strategist-run-strong", "{v}");
    assert_eq!(strong.hits(), 1, "{v}");
    assert_eq!(small.hits(), 5, "{v}");
}

#[tokio::test]
async fn a_second_run_of_the_session_does_not_ask_the_stronger_model_again() {
    let e = env();
    let mut slowish = scored(0.4);
    slowish.delay_ms = 100;
    let (_small, strong, body) = with_stronger(&e, "run-again", "strategist-run-again", slowish).await;
    allow_paid_setting(&e.state);
    let body = with(body, "allow_paid", json!(true));
    started(&e.app, body.clone()).await;
    until(|| strong.hits() == 1).await;
    halt_run(&e.app, "run-again").await;
    started(&e.app, body).await;
    finished(&e.app, "run-again").await;
    assert_eq!(strong.hits(), 1);
}

#[tokio::test]
async fn an_unrecorded_stronger_step_is_not_sent() {
    let e = env();
    let (_small, strong, body) = with_stronger(&e, "run-mark", "strategist-run-mark", scored(0.4)).await;
    allow_paid_setting(&e.state);
    run_sql(
        &e.state,
        "CREATE TRIGGER no_mark BEFORE UPDATE OF used_stronger ON strategist_step_runs
         BEGIN SELECT RAISE(ABORT, 'blocked'); END",
    );
    started(&e.app, with(body, "allow_paid", json!(true))).await;
    let v = finished(&e.app, "run-mark").await;
    assert!(why(&v).contains("could not record"), "{v}");
    assert_eq!(strong.hits(), 0);
}

#[tokio::test]
async fn the_mark_of_a_kept_session_is_not_pruned() {
    let e = env();
    local(&e.state, scored(0.95)).await;
    let mut sql = String::from(
        "INSERT INTO strategist_step_sessions VALUES ('marked', 12, 1000, 1.0, 3, 'api_ok', NULL, '2999', '2999');
         INSERT INTO strategist_step_runs VALUES ('m', 'marked', 'ended', '', NULL, 1, 'big', NULL, NULL, '2000');
         INSERT INTO strategist_step_runs VALUES ('old', 'gone', 'ended', '', NULL, 1, 'big', NULL, NULL, '2000');",
    );
    for i in 0..200 {
        sql.push_str(&format!(
            "INSERT INTO strategist_step_runs VALUES ('r{i}', 'other', 'ended', '', NULL, 0, NULL, NULL, NULL, '2001');"
        ));
    }
    run_sql(&e.state, &sql);
    started(&e.app, goal("run-prune")).await;
    finished(&e.app, "run-prune").await;
    let count = |id: &str| number(&e.state, &format!("SELECT COUNT(*) FROM strategist_step_runs WHERE run_id = '{id}'"));
    assert_eq!((count("m"), count("old")), (1.0, 0.0));
}

#[tokio::test]
async fn a_lock_turned_on_during_a_run_stops_the_paid_steps() {
    let e = env();
    let mut slow = scored(0.4);
    slow.delay_ms = 300;
    let api = paid(&e.state, "strategist-run-lock", 1.0, slow).await;
    started(&e.app, paid_goal("run-lock", "strategist-run-lock")).await;
    until(|| api.hits() == 1).await;
    lock(&e.state, true);
    let v = finished(&e.app, "run-lock").await;
    assert_eq!(v["run"]["state"], "ended", "{v}");
    assert!(why(&v).contains("Local Only is on"), "{v}");
    assert_eq!(api.hits(), 1);
}

#[tokio::test]
async fn a_run_left_without_a_task_is_interrupted_and_marked_at_the_start() {
    let e = env();
    run_sql(
        &e.state,
        "INSERT INTO strategist_step_runs (run_id, session_id, state, created_at) VALUES ('r1', 'run-gone', 'running', '2000')",
    );
    let v = view(&e.app, "run-gone").await;
    assert_eq!(v["run"]["state"], "interrupted", "{v}");
    assert!(!why(&v).contains("gateway"), "{v}");
    let (st, v) = halt_run(&e.app, "run-gone").await;
    assert_eq!(st, StatusCode::OK, "{v}");
    assert_eq!(v["state"], "not_running");

    fail_interrupted_steps(&e.state.db).unwrap();
    let marked = "SELECT COUNT(*) FROM strategist_step_runs WHERE state = 'interrupted'";
    assert_eq!(number(&e.state, marked), 1.0);
}

/// A local answer to a step gets the limit of calls the owner can stop.
#[tokio::test]
async fn a_local_answer_may_take_as_long_as_a_stoppable_one() {
    use crate::providers::net;
    net::TEST_WAITS.set(Some(net::Waits {
        answer_local: Duration::from_millis(300),
        answer_local_stoppable: Duration::from_secs(20),
        ..net::SHORT_WAITS
    }));
    let e = env();
    let mut slow = scored(0.95);
    slow.delay_ms = 1_500;
    local(&e.state, slow).await;
    let (st, v) = step(&e.app, ask("slow-s1")).await;
    assert_eq!(st, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn only_the_owner_starts_reads_and_stops_runs() {
    let e = env();
    let mock = local(&e.state, scored(0.5)).await;
    let sid = e
        .state
        .db
        .create_session("c", "local_only", "qwen3", "ollama", "Auto", "Standard", "native")
        .unwrap()
        .id;
    let agent = json!({ "agent_id": "coder", "session_id": sid, "caps": ["tools.call"] });
    let phone = json!({ "name": "Phone", "scopes": ["read_approvals", "decide_approvals"] });
    for (kind, request) in [("agents", agent), ("devices", phone)] {
        let uri = format!("/api/principals/{kind}");
        let (st, v) = call(&e.app, "POST", &uri, ROOT, Some(request)).await;
        assert_eq!(st, StatusCode::CREATED, "{v}");
        let token = v["token"].as_str().unwrap().to_string();
        for (method, uri, body) in [
            ("POST", RUN, Some(goal("run-auth"))),
            ("GET", RUN, None),
            ("POST", RUN_STOP, Some(json!({ "session_id": "run-auth" }))),
        ] {
            let (st, v) = call(&e.app, method, uri, &token, body).await;
            assert_eq!(st, StatusCode::FORBIDDEN, "{kind} {method} {uri}: {v}");
        }
    }
    assert_eq!(mock.hits(), 0);
}

/// Without the gateway's own token check in front, the handlers still refuse.
#[tokio::test]
async fn the_run_handlers_refuse_an_agent_by_themselves() {
    use crate::principal::{AgentPrincipal, Principal};
    let e = env();
    let agent = Principal::Agent(AgentPrincipal {
        id: "p".into(),
        agent_id: "a".into(),
        session_id: "s".into(),
        caps: vec![],
        max_sandbox_mode: crate::sandbox::SandboxMode::ReadOnly,
        expires_at: i64::MAX,
        lineage: Default::default(),
    });
    for (method, uri) in [
        ("POST", "/router/strategist/run"),
        ("GET", "/router/strategist/run"),
        ("POST", "/router/strategist/run/stop"),
    ] {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        request.extensions_mut().insert(agent.clone());
        let app: Router = routes().with_state(e.state.clone());
        let status = app.oneshot(request).await.unwrap().status();
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
}
