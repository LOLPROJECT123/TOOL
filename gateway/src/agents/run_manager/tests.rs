//! The run manager, with a program and a gate that are only in memory. The
//! clock stands still unless a test moves it.

use super::*;
use crate::agents::channel::{Call, Cause, Limits, Refusal, Reply, Usage};
use std::path::Path;
use tokio::io::{duplex, AsyncBufReadExt, AsyncWriteExt, DuplexStream};
use tokio::time::advance;

/// The test's ends of a program that has started.
struct Program {
    says: DuplexStream,
    hears: BufReader<DuplexStream>,
    asked: oneshot::Receiver<()>,
    done: oneshot::Sender<Ending>,
}

impl Program {
    async fn say(&mut self, line: &str) {
        self.says.write_all(format!("{line}\n").as_bytes()).await.unwrap();
    }

    async fn hear(&mut self) -> String {
        let mut line = String::new();
        self.hears.read_line(&mut line).await.unwrap();
        line
    }
}

enum Starts {
    Well,
    Fails,
    Panics,
    /// It starts, and then waiting for its end panics.
    Breaks,
}

struct Fake {
    how: Starts,
    program: oneshot::Sender<Program>,
}

impl Launcher for Fake {
    async fn launch(self) -> Result<Launched, String> {
        match self.how {
            Starts::Fails => return Err("no such program".into()),
            Starts::Panics => panic!("a launcher that panics"),
            Starts::Well | Starts::Breaks => {}
        }
        let (says, output) = duplex(64 * 1024);
        let (input, hears) = duplex(64 * 1024);
        let (end, asked) = oneshot::channel();
        let (done, ended) = oneshot::channel();
        let program = Program { says, hears: BufReader::new(hears), asked, done };
        let breaks = matches!(self.how, Starts::Breaks);
        self.program.send(program).ok();
        Ok(Launched {
            output: Box::new(output),
            input: Box::new(input),
            end,
            ended: Box::pin(async move {
                assert!(!breaks, "a wait that panics");
                ended.await.unwrap_or(Ending::Unconfirmed)
            }),
        })
    }
}

#[derive(Clone, Copy)]
enum Answers {
    Replies,
    Refuses,
    Panics,
}

struct FakeGate(Answers);

impl Gate for FakeGate {
    async fn call(&self, _: Call) -> Result<Reply, Refusal> {
        match self.0 {
            Answers::Replies => {
                let usage = Usage { input_tokens: 3, output_tokens: 4, estimated: false };
                Ok(Reply { text: "a".into(), tool_calls: Vec::new(), usage })
            }
            Answers::Refuses => Err(Refusal { cause: Cause::Policy, reason: "no".into() }),
            Answers::Panics => panic!("a gate that panics"),
        }
    }
}

impl RunGate for FakeGate {
    fn cost_usd(&self) -> Option<f64> {
        Some(0.25)
    }
}

const ASKS: &str = r#"{"type":"model_call","id":"1","messages":[{"role":"user","content":"q"}]}"#;
const DONE: &str = r#"{"type":"finished","ok":true}"#;

fn manager(dir: &Path) -> RunManager {
    RunManager::new(Database::open(&dir.join("harness.db")).unwrap())
}

fn new_run() -> NewRun<'static> {
    NewRun {
        adapter: "pi",
        adapter_version: None,
        session_id: "s1",
        principal_id: "p1",
        worktree_id: None,
        provider: "ollama",
        model_id: "model-of-the-test",
        sandbox_mode: "ReadOnly",
        limits: Limits::chosen(Some(1), None, None, None),
        max_usd: 0.0,
    }
}

fn go(
    manager: &RunManager,
    how: Starts,
    answers: Answers,
) -> (Result<String, String>, oneshot::Receiver<Program>) {
    let (program, started) = oneshot::channel();
    let launcher = Fake { how, program };
    let gate = Arc::new(FakeGate(answers));
    let id = manager.start("owner", &new_run(), "task-marker-5823".into(), launcher, gate);
    (id, started)
}

fn go_with(
    manager: &RunManager,
    how: Starts,
    with: With<'_>,
) -> (Result<Begun, String>, oneshot::Receiver<Program>) {
    let (program, started) = oneshot::channel();
    let launcher = Fake { how, program };
    let gate = Arc::new(FakeGate(Answers::Replies));
    let task = "task-marker-5823".into();
    let begun = manager.start_with(with, "owner", &new_run(), task, launcher, gate);
    (begun, started)
}

const KEY: &str = "0123456789abcdef0123456789abcdef";

fn keyed() -> With<'static> {
    With { key: Some(KEY), at_end: None }
}

/// An end hook that answers `answer`, and what it was told.
fn noting(answer: Option<u32>) -> (With<'static>, Arc<Mutex<Vec<Ended>>>) {
    let told = Arc::new(Mutex::new(Vec::new()));
    let notes = told.clone();
    let at_end: AtEnd = Box::new(move |ended| {
        Box::pin(async move {
            notes.lock().unwrap().push(ended);
            answer
        })
    });
    (With { key: None, at_end: Some(at_end) }, told)
}

/// A run whose program has been told its task.
async fn running(manager: &RunManager, answers: Answers) -> (String, Program) {
    let (id, started) = go(manager, Starts::Well, answers);
    let id = id.unwrap();
    let mut program = started.await.unwrap();
    assert!(program.hear().await.contains("task-marker-5823"));
    (id, program)
}

/// Let the run's task go on until `so`. No time passes.
async fn until(mut so: impl FnMut() -> bool) {
    for _ in 0..10_000 {
        if so() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("it never happened");
}

fn one(manager: &RunManager, id: &str) -> View {
    manager.one(id).unwrap().unwrap()
}

async fn recorded(manager: &RunManager, id: &str) -> View {
    until(|| one(manager, id).run.state != "running").await;
    one(manager, id)
}

fn free(manager: &RunManager) -> bool {
    lock(&manager.slot).as_ref().is_none_or(|live| !live.busy)
}

/// End a run that is still going, and see the place given back.
async fn finish_well(manager: &RunManager, mut program: Program) {
    program.say(DONE).await;
    (&mut program.asked).await.unwrap();
    program.done.send(Ending::Exited(Some(0))).unwrap();
    until(|| free(manager)).await;
}

fn sql(manager: &RunManager, sql: &str) {
    manager.db.with_conn(|c| Ok(c.execute_batch(sql)?)).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_second_run_is_refused_and_nothing_is_launched_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (first, program) = running(&manager, Answers::Replies).await;
    let (second, launched) = go(&manager, Starts::Well, Answers::Replies);
    assert_eq!(second, Err(BUSY.to_string()));
    assert!(launched.await.is_err());
    assert_eq!(manager.list().unwrap().len(), 1);

    finish_well(&manager, program).await;
    assert!(!manager.stop(&first));
    let (third, program) = running(&manager, Answers::Replies).await;
    let listed: Vec<String> = manager.list().unwrap().into_iter().map(|v| v.id).collect();
    assert_eq!(listed, [third, first]);
    finish_well(&manager, program).await;
}

#[tokio::test(start_paused = true)]
async fn without_a_record_nothing_is_launched() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    sql(&manager, "DROP TABLE agent_runs");
    for _ in 0..2 {
        let (id, launched) = go(&manager, Starts::Well, Answers::Replies);
        assert_ne!(id.unwrap_err(), BUSY);
        assert!(launched.await.is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn a_launch_that_fails_is_recorded_as_never_started() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (id, _) = go(&manager, Starts::Fails, Answers::Replies);
    let view = recorded(&manager, &id.unwrap()).await;
    assert_eq!((view.run.state.as_str(), view.ended), ("never_started", true));
    until(|| free(&manager)).await;
}

#[tokio::test(start_paused = true)]
async fn progress_is_kept_to_the_newest_lines_cut_and_never_stored() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (id, mut program) = running(&manager, Answers::Replies).await;
    let long = "x".repeat(600);
    for n in 0..MOST_LINES + 5 {
        let line = format!(r#"{{"type":"progress","text":"line-marker {n} {long}"}}"#);
        program.say(&line).await;
    }
    finish_well(&manager, program).await;

    let kept = one(&manager, &id).progress;
    assert_eq!(kept.len(), MOST_LINES);
    assert!(kept[0].starts_with("line-marker 5 "));
    assert!(kept.iter().all(|line| line.chars().count() == MOST_LINE_CHARS));
    let on_disk: Vec<u8> = std::fs::read_dir(dir.path())
        .unwrap()
        .flat_map(|file| std::fs::read(file.unwrap().path()).unwrap())
        .collect();
    let holds = |text: &str| on_disk.windows(text.len()).any(|w| w == text.as_bytes());
    assert!(holds("model-of-the-test"), "the search sees what is stored");
    assert!(!holds("line-marker"));
    assert!(!holds("task-marker"));

    let (_, program) = running(&manager, Answers::Replies).await;
    assert!(one(&manager, &id).progress.is_empty());
    finish_well(&manager, program).await;
}

#[tokio::test(start_paused = true)]
async fn counts_are_recorded_while_the_run_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (id, mut program) = running(&manager, Answers::Replies).await;
    program.say(ASKS).await;
    assert!(program.hear().await.contains("model_reply"));
    let row = runs::get(&manager.db, &id).unwrap().unwrap();
    assert_eq!((row.tally.calls, row.tally.input_tokens, row.tally.output_tokens), (1, 3, 4));

    // Another gateway on the same data cannot call a run of this one over.
    sql(&manager, "UPDATE agent_runs SET state = 'interrupted'");
    let view = one(&manager, &id);
    assert_eq!((view.run.state.as_str(), view.ended), ("running", false));
    assert_eq!(view.run.tally.calls, 1);

    finish_well(&manager, program).await;
    assert_eq!(one(&manager, &id).run.cost_usd, Some(0.25));
}

#[derive(Debug, Clone, Copy)]
enum By {
    Stop,
    Time,
    Program,
    Gone,
    Garbage,
    Gate,
}

#[tokio::test(start_paused = true)]
async fn every_end_asks_for_the_program_to_end_and_waits_for_the_answer() {
    let cases = [
        (By::Stop, "stopped"),
        (By::Time, "time_limit"),
        (By::Program, "finished"),
        (By::Gone, "failed"),
        (By::Garbage, "unreadable"),
        (By::Gate, "refused"),
    ];
    for (by, state) in cases {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(dir.path());
        let (id, mut program) = running(&manager, Answers::Refuses).await;
        match by {
            By::Stop => assert!(manager.stop(&id)),
            By::Time => advance(Duration::from_secs(61)).await,
            By::Program => program.say(DONE).await,
            By::Gone => program.says.shutdown().await.unwrap(),
            By::Garbage => program.say("not a line of the protocol").await,
            By::Gate => {
                for _ in 0..channel::REFUSED_IN_A_ROW {
                    program.say(ASKS).await;
                }
            }
        }
        (&mut program.asked).await.unwrap();
        let view = one(&manager, &id);
        assert_eq!((view.run.state.as_str(), view.ended), ("running", false), "{by:?}");
        program.done.send(Ending::Exited(Some(7))).unwrap();
        let view = recorded(&manager, &id).await;
        assert_eq!((view.run.state.as_str(), view.ended), (state, true), "{by:?}");
        assert_eq!(view.run.exit_code, Some(7), "{by:?}");
        until(|| free(&manager)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_end_the_launcher_cannot_confirm_is_not_called_ended() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (id, mut program) = running(&manager, Answers::Replies).await;
    program.say(DONE).await;
    (&mut program.asked).await.unwrap();
    program.done.send(Ending::Unconfirmed).unwrap();
    let view = recorded(&manager, &id).await;
    assert_eq!((view.run.state.as_str(), view.ended), ("end_unconfirmed", false));
    assert!(!manager.stop(&id));
    let (next, launched) = go(&manager, Starts::Well, Answers::Replies);
    assert_eq!(next, Err(NOT_OVER.to_string()));
    assert!(launched.await.is_err());
}

#[tokio::test(start_paused = true)]
async fn silence_is_not_an_end_and_a_late_answer_gives_the_place_back() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (id, mut program) = running(&manager, Answers::Replies).await;
    program.say(DONE).await;
    (&mut program.asked).await.unwrap();
    advance(END_WAIT + Duration::from_secs(1)).await;
    let view = recorded(&manager, &id).await;
    assert_eq!((view.run.state.as_str(), view.ended), ("end_unconfirmed", false));
    assert_eq!(go(&manager, Starts::Well, Answers::Replies).0, Err(NOT_OVER.to_string()));

    program.done.send(Ending::Exited(Some(0))).unwrap();
    until(|| free(&manager)).await;
    // What was recorded stays: when it ended is still not known.
    assert_eq!(one(&manager, &id).run.state, "end_unconfirmed");
}

#[tokio::test(start_paused = true)]
async fn a_panic_leaves_a_record_and_gives_the_place_back() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (id, mut program) = running(&manager, Answers::Panics).await;
    program.say(ASKS).await;
    (&mut program.asked).await.unwrap();
    program.done.send(Ending::Exited(None)).unwrap();
    let view = recorded(&manager, &id).await;
    assert_eq!((view.run.state.as_str(), view.run.tally.calls), ("failed", 1));
    until(|| free(&manager)).await;
}

#[tokio::test(start_paused = true)]
async fn when_nobody_knows_whether_a_program_runs_no_other_is_started() {
    for how in [Starts::Panics, Starts::Breaks] {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(dir.path());
        let (id, started) = go(&manager, how, Answers::Replies);
        if let Ok(mut program) = started.await {
            program.say(DONE).await;
        }
        let view = recorded(&manager, &id.unwrap()).await;
        assert_eq!((view.run.state.as_str(), view.ended), ("interrupted", false));
        until(|| lock(&manager.slot).as_ref().is_some_and(|live| live.recorded)).await;
        let (next, launched) = go(&manager, Starts::Well, Answers::Replies);
        assert_eq!(next, Err(NOT_OVER.to_string()));
        assert!(launched.await.is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn a_repeated_key_is_answered_with_the_first_run_during_it_and_after() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (first, started) = go_with(&manager, Starts::Well, keyed());
    let first = first.unwrap();
    assert!(!first.already);
    let program = started.await.unwrap();

    let again = || {
        let (begun, launched) = go_with(&manager, Starts::Well, keyed());
        assert_eq!(begun, Ok(Begun { id: first.id.clone(), already: true }));
        launched
    };
    assert!(again().await.is_err(), "nothing is launched for a repeat");
    assert_eq!(manager.busy(), Some(BUSY));
    finish_well(&manager, program).await;
    assert!(again().await.is_err());
    assert_eq!(manager.busy(), None);
    assert_eq!(manager.of_key(KEY), Ok(Some(first.id.clone())));
    assert_eq!(manager.list().unwrap().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_starts_at_once_with_one_key_make_one_run() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let gate = Arc::new(std::sync::Barrier::new(2));
    let both: Vec<_> = (0..2)
        .map(|_| {
            let (manager, gate) = (manager.clone(), gate.clone());
            tokio::spawn(async move {
                gate.wait();
                let (begun, _) = go_with(&manager, Starts::Fails, keyed());
                begun.unwrap()
            })
        })
        .collect();
    let mut answers = Vec::new();
    for one in both {
        answers.push(one.await.unwrap());
    }
    assert_eq!(answers[0].id, answers[1].id);
    assert_ne!(answers[0].already, answers[1].already);
    assert_eq!(manager.list().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn the_end_hook_is_told_how_the_run_ended_before_the_row_says_so() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (told, heard) = oneshot::channel();
    let (answer, answered) = oneshot::channel::<u32>();
    let at_end: AtEnd = Box::new(move |ended| {
        Box::pin(async move {
            told.send(ended).unwrap();
            answered.await.ok()
        })
    });
    let with = With { key: None, at_end: Some(at_end) };
    let (begun, started) = go_with(&manager, Starts::Well, with);
    let id = begun.unwrap().id;
    let mut program = started.await.unwrap();
    assert!(manager.stop(&id));
    (&mut program.asked).await.unwrap();
    program.done.send(Ending::Exited(Some(0))).unwrap();

    assert_eq!(heard.await.unwrap(), Ended::Stopped);
    assert_eq!(runs::get(&manager.db, &id).unwrap().unwrap().state, "running");
    assert_eq!(manager.busy(), Some(BUSY));
    answer.send(3).unwrap();
    let view = recorded(&manager, &id).await;
    assert_eq!((view.run.state.as_str(), view.run.changed_files), ("stopped", Some(3)));
    until(|| free(&manager)).await;
}

#[tokio::test(start_paused = true)]
async fn a_program_that_never_started_still_reaches_the_end_hook() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (with, told) = noting(Some(0));
    let (begun, _) = go_with(&manager, Starts::Fails, with);
    let view = recorded(&manager, &begun.unwrap().id).await;
    assert_eq!((view.run.state.as_str(), view.run.changed_files), ("never_started", Some(0)));
    assert_eq!(*told.lock().unwrap(), [Ended::NeverStarted]);
}

#[tokio::test(start_paused = true)]
async fn an_end_hook_that_panics_or_never_answers_still_leaves_a_record() {
    fn fails() -> Option<u32> {
        panic!("a hook that panics")
    }
    let panics: AtEnd = Box::new(|_| Box::pin(async { fails() }));
    let panics_at_once: AtEnd = Box::new(|_| panic!("a hook that panics"));
    let hangs: AtEnd = Box::new(|_| Box::pin(std::future::pending::<Option<u32>>()));
    for at_end in [panics, panics_at_once, hangs] {
        let dir = tempfile::tempdir().unwrap();
        let manager = manager(dir.path());
        let with = With { key: None, at_end: Some(at_end) };
        let (begun, started) = go_with(&manager, Starts::Well, with);
        let id = begun.unwrap().id;
        let mut program = started.await.unwrap();
        program.say(DONE).await;
        (&mut program.asked).await.unwrap();
        program.done.send(Ending::Exited(Some(0))).unwrap();
        // The paused clock goes on to the hook's limit when nothing else can.
        tokio::time::sleep(HOOK_WAIT + Duration::from_secs(1)).await;
        let view = recorded(&manager, &id).await;
        assert_eq!((view.run.state.as_str(), view.run.changed_files), ("finished", None));
        until(|| free(&manager)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn the_end_hook_is_not_called_while_the_program_may_still_run() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (with, told) = noting(Some(2));
    let (begun, started) = go_with(&manager, Starts::Well, with);
    let id = begun.unwrap().id;
    let mut program = started.await.unwrap();
    program.say(DONE).await;
    (&mut program.asked).await.unwrap();
    program.done.send(Ending::Unconfirmed).unwrap();
    let view = recorded(&manager, &id).await;
    assert_eq!((view.run.state.as_str(), view.run.changed_files), ("end_unconfirmed", None));
    assert!(told.lock().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_late_confirmation_calls_the_end_hook_and_keeps_the_recorded_end() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    let (with, told) = noting(Some(2));
    let (begun, started) = go_with(&manager, Starts::Well, with);
    let id = begun.unwrap().id;
    let mut program = started.await.unwrap();
    program.say(DONE).await;
    (&mut program.asked).await.unwrap();
    advance(END_WAIT + Duration::from_secs(1)).await;
    let view = recorded(&manager, &id).await;
    assert_eq!((view.run.state.as_str(), view.run.changed_files), ("end_unconfirmed", None));
    assert!(told.lock().unwrap().is_empty());

    program.done.send(Ending::Exited(Some(0))).unwrap();
    until(|| free(&manager)).await;
    assert_eq!(*told.lock().unwrap(), [Ended::Finished]);
    let view = one(&manager, &id);
    assert_eq!((view.run.state.as_str(), view.ended), ("end_unconfirmed", false));
    assert_eq!((view.run.changed_files, view.run.exit_code), (Some(2), None));
}

#[tokio::test]
async fn a_run_that_is_not_of_this_manager_is_read_from_the_table() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager(dir.path());
    sql(
        &manager,
        "INSERT INTO agent_runs (id, started_by, adapter, session_id, principal_id, provider,
             model_id, sandbox_mode, max_seconds, max_calls, max_tokens, max_reply_tokens,
             max_usd, state, created_at)
         VALUES ('r1', 'another', 'pi', 's1', 'p1', 'ollama', 'm', 'ReadOnly', 1, 1, 1, 1, 0,
             'running', '2027-01-01T00:00:00+00:00')",
    );
    let view = one(&manager, "r1");
    assert_eq!((view.run.state.as_str(), view.ended), ("running", false));
    assert!(view.progress.is_empty());
    assert!(!manager.stop("r1"));
    assert_eq!(manager.list().unwrap(), [view]);
    assert!(manager.one("none").unwrap().is_none());
}
