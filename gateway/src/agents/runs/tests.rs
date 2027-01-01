//! Run records, in a database of the test's own.

use super::*;
use crate::agents::channel::Refusal;
use std::path::Path;

fn open(dir: &Path) -> Database {
    Database::open(&dir.join("harness.db")).unwrap()
}

fn new_run() -> NewRun<'static> {
    NewRun {
        adapter: "pi",
        adapter_version: None,
        session_id: "s1",
        principal_id: "p1",
        worktree_id: None,
        provider: "ollama",
        model_id: "m",
        sandbox_mode: "ReadOnly",
        limits: Limits::default(),
        max_usd: 0.0,
    }
}

fn outcome(ended: Ended) -> Outcome {
    let tally = Tally {
        calls: 3,
        calls_without_answer: 1,
        input_tokens: 10,
        output_tokens: 5,
        estimated: true,
        bytes_in: 7,
        bytes_out: 9,
    };
    Outcome {
        ended,
        tally,
        cost_usd: None,
        exit_code: Some(0),
        changed_files: None,
    }
}

fn sql(db: &Database, sql: &str) {
    db.with_conn(|c| Ok(c.execute_batch(sql)?)).unwrap();
}

fn texts(db: &Database, sql: &str) -> Vec<String> {
    db.with_conn(|c| {
        let mut rows = c.prepare(sql)?;
        let rows = rows.query_map([], |r| r.get(0))?;
        Ok(rows.collect::<Result<Vec<String>, _>>()?)
    })
    .unwrap()
}

const AUDITED: &str = "SELECT outcome FROM audit_log WHERE tool_name = 'agent_run' ORDER BY rowid";
const COLUMNS: &str = "SELECT name FROM pragma_table_info('agent_runs') ORDER BY cid";

/// A new column has to be added here, after asking whether it could hold text
/// of a task, a reply or a file.
#[test]
fn the_table_has_these_columns_and_no_other() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    assert_eq!(
        texts(&db, COLUMNS),
        [
            "id", "started_by", "adapter", "adapter_version", "session_id", "principal_id",
            "worktree_id", "provider", "model_id", "sandbox_mode", "max_seconds", "max_calls",
            "max_tokens", "max_reply_tokens", "max_usd", "state", "refused_for", "created_at",
            "ended_at", "model_calls", "calls_without_answer", "input_tokens", "output_tokens",
            "tokens_estimated", "bytes_in", "bytes_out", "cost_usd", "exit_code", "changed_files",
        ]
    );
}

#[test]
fn a_database_from_before_the_table_gets_it_and_keeps_what_it_had() {
    let dir = tempfile::tempdir().unwrap();
    let old = open(dir.path());
    sql(&old, "DROP TABLE agent_runs;");
    old.record_audit("s0", "owner", "other", "x", "ReadOnly", None, None, "done", "y").unwrap();
    drop(old);

    let db = open(dir.path());
    assert!(!texts(&db, COLUMNS).is_empty());
    start(&db, "owner", &new_run()).unwrap().finish(&outcome(Ended::Finished)).unwrap();
    assert_eq!(texts(&db, "SELECT session_id FROM audit_log ORDER BY rowid")[0], "s0");
}

#[test]
fn a_run_is_recorded_counted_and_ended_once() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let run = start(&db, "owner", &new_run()).unwrap();
    let id = run.id().to_string();
    let row = get(&db, &id).unwrap().unwrap();
    assert_eq!((row.state.as_str(), row.tally, row.cost_usd), ("running", Tally::default(), None));
    let limits = "SELECT max_seconds || ' ' || max_calls || ' ' || max_tokens || ' '
                  || max_reply_tokens || ' ' || sandbox_mode FROM agent_runs";
    assert_eq!(texts(&db, limits), ["1800 40 1000000 4096 ReadOnly"]);

    run.count(&outcome(Ended::Stopped).tally).unwrap();
    assert_eq!(get(&db, &id).unwrap().unwrap().tally, outcome(Ended::Stopped).tally);

    assert!(run.finish(&outcome(Ended::Refused(Cause::Policy))).unwrap());
    let ended = get(&db, &id).unwrap().unwrap();
    assert_eq!((ended.state.as_str(), ended.refused_for.as_deref()), ("refused", Some("policy")));
    assert!(ended.ended_at.is_some());
    // Not known stays not known.
    assert_eq!((ended.cost_usd, ended.changed_files, ended.exit_code), (None, None, Some(0)));

    // A state never goes back or changes.
    let mut later = outcome(Ended::Finished);
    later.tally.calls = 99;
    assert!(!end(&db, "owner", &id, &later).unwrap());
    count(&db, &id, &later.tally).unwrap();
    assert_eq!(interrupt(&db, "gateway", "started_by <> ?2", "another").unwrap(), 0);
    assert_eq!(get(&db, &id).unwrap().unwrap(), ended);
    assert_eq!(texts(&db, AUDITED), ["intent", "refused"]);
    assert_eq!(
        texts(&db, "SELECT DISTINCT sandbox_mode FROM audit_log WHERE tool_name = 'agent_run'"),
        ["ReadOnly"]
    );
}

#[test]
fn only_runs_of_another_start_are_marked_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let run = start(&db, "owner", &new_run()).unwrap();
    let id = run.id().to_string();
    assert_eq!(mark_interrupted_at_start(&db).unwrap(), 0);
    assert_eq!(get(&db, &id).unwrap().unwrap().state, "running");

    // As a later start on the same data sees it.
    assert_eq!(interrupt(&db, "gateway", "started_by <> ?2", "later").unwrap(), 1);
    let row = get(&db, &id).unwrap().unwrap();
    assert_eq!((row.state.as_str(), row.ended_at), ("interrupted", None));
    assert_eq!(texts(&db, AUDITED), ["intent", "interrupted"]);

    // The run was alive after all: its counts and its real end are kept.
    run.count(&outcome(Ended::Finished).tally).unwrap();
    assert_eq!(get(&db, &id).unwrap().unwrap().tally, outcome(Ended::Finished).tally);
    assert!(run.finish(&outcome(Ended::Finished)).unwrap());
    let row = get(&db, &id).unwrap().unwrap();
    assert_eq!(row.state, "finished");
    assert!(row.ended_at.is_some());
}

#[test]
fn a_run_whose_task_panics_is_not_left_running() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    let run = start(&db, "owner", &new_run()).unwrap();
    let id = run.id().to_string();
    let task = std::thread::spawn(move || {
        let _run = run;
        panic!("on purpose, by the test");
    });
    assert!(task.join().is_err());
    let row = get(&db, &id).unwrap().unwrap();
    assert_eq!((row.state.as_str(), row.ended_at), ("interrupted", None));
    assert_eq!(texts(&db, AUDITED), ["intent", "interrupted"]);
}

#[test]
fn without_the_audit_entry_nothing_is_recorded_to_run() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sql(&db, "CREATE TRIGGER no_audit BEFORE INSERT ON audit_log BEGIN SELECT RAISE(ABORT, 'no'); END;");
    assert_eq!(start(&db, "owner", &new_run()).err(), Some(NO_AUDIT.to_string()));
    assert!(texts(&db, "SELECT id FROM agent_runs").is_empty());
}

#[test]
fn a_run_that_cannot_be_recorded_is_not_started() {
    let dir = tempfile::tempdir().unwrap();
    let db = open(dir.path());
    sql(&db, "CREATE TRIGGER no_run BEFORE INSERT ON agent_runs BEGIN SELECT RAISE(ABORT, 'no'); END;");
    assert_eq!(start(&db, "owner", &new_run()).err(), Some(NO_ROW.to_string()));
    assert_eq!(texts(&db, AUDITED), ["intent", "not_started"]);
}

#[test]
fn each_way_the_channel_ends_has_a_state() {
    let no = Refusal { cause: Cause::Limit, reason: "why".into() };
    for (end, state) in [
        (End::Finished { ok: true }, "finished"),
        (End::Finished { ok: false }, "failed"),
        (End::Closed, "failed"),
        (End::Unreadable, "unreadable"),
        (End::TooMuch, "too_much"),
        (End::TimeLimit, "time_limit"),
        (End::Refused(no), "refused"),
        (End::Stopped, "stopped"),
    ] {
        assert_eq!(Ended::from(&end).as_str(), state, "{end:?}");
    }
}
