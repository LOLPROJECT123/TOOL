//! The channel, with the test in the agent program's place and a stand-in gate.

use super::*;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use tokio::io::{duplex, BufReader, DuplexStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

/// Only so that a test which waits for something that never comes ends.
const HANG: Duration = Duration::from_secs(30);

/// Answers once the test lets it, and keeps what it was asked.
struct Fake {
    asked: Mutex<Vec<Call>>,
    refuse: Mutex<Option<Refusal>>,
    /// One permit, one answer.
    may: Semaphore,
    /// Set while a call is in the gate and dropped with it.
    inside: watch::Sender<bool>,
}

struct Inside<'a>(&'a watch::Sender<bool>);

impl Drop for Inside<'_> {
    fn drop(&mut self) {
        self.0.send_replace(false);
    }
}

impl Fake {
    fn new(answers: usize) -> Arc<Self> {
        Arc::new(Fake {
            asked: Mutex::default(),
            refuse: Mutex::default(),
            may: Semaphore::new(answers),
            inside: watch::Sender::new(false),
        })
    }

    fn asked(&self) -> usize {
        self.asked.lock().unwrap().len()
    }

    async fn inside(&self, want: bool) {
        let mut inside = self.inside.subscribe();
        let seen = timeout(HANG, inside.wait_for(|now| *now == want)).await;
        assert!(seen.is_ok(), "the gate was not {want}");
    }
}

impl Gate for Arc<Fake> {
    async fn call(&self, call: Call) -> Result<Reply, Refusal> {
        self.asked.lock().unwrap().push(call);
        self.inside.send_replace(true);
        let _inside = Inside(&self.inside);
        self.may.acquire().await.unwrap().forget();
        if let Some(why) = self.refuse.lock().unwrap().clone() {
            return Err(why);
        }
        Ok(Reply {
            text: "an answer".into(),
            tool_calls: Vec::new(),
            usage: Usage { input_tokens: 10, output_tokens: 5, estimated: false },
        })
    }
}

struct Agent {
    to: DuplexStream,
    from: BufReader<DuplexStream>,
    stop: watch::Sender<bool>,
    progress: Arc<Mutex<Vec<String>>>,
    run: JoinHandle<(End, Tally)>,
}

impl Agent {
    fn start(gate: Arc<Fake>, limits: Limits) -> Self {
        let (to, theirs) = duplex(64 * 1024);
        let (ours, from) = duplex(64 * 1024);
        let (stop, stopped) = watch::channel(false);
        let progress = Arc::new(Mutex::new(Vec::new()));
        let shown = progress.clone();
        let run = tokio::spawn(async move {
            let from = BufReader::new(theirs);
            let seen = |seen: Seen<'_>| {
                if let Seen::Progress(text) = seen {
                    shown.lock().unwrap().push(text.to_string());
                }
            };
            run(from, ours, "the task", false, limits, &gate, stopped, seen).await
        });
        Agent { to, from: BufReader::new(from), stop, progress, run }
    }

    /// Started, and the task taken.
    async fn ready(gate: Arc<Fake>, limits: Limits) -> Self {
        let mut agent = Agent::start(gate, limits);
        let task = agent.hear().await;
        assert_eq!(task, json!({ "type": "task", "text": "the task", "resume": false }));
        agent
    }

    async fn say(&mut self, line: &str) {
        // The run may have ended without reading all of it.
        let _ = self.to.write_all(format!("{line}\n").as_bytes()).await;
    }

    async fn ask(&mut self, id: &str) {
        self.say(&call(id).to_string()).await;
    }

    async fn hear(&mut self) -> Value {
        let mut line = String::new();
        let read = timeout(HANG, self.from.read_line(&mut line)).await;
        assert!(read.expect("nothing came").unwrap() > 0, "the pipe ended");
        serde_json::from_str(&line).unwrap()
    }

    async fn ended(self) -> (End, Tally) {
        timeout(HANG, self.run).await.expect("still running").unwrap()
    }
}

fn call(id: &str) -> Value {
    json!({ "type": "model_call", "id": id, "messages": [{ "role": "user", "content": "hello" }] })
}

fn calls(most: u32) -> Limits {
    Limits::chosen(None, Some(most), None, None)
}

fn policy(reason: &str) -> Refusal {
    Refusal { cause: Cause::Policy, reason: reason.into() }
}

#[tokio::test]
async fn a_call_is_answered_and_counted() {
    let gate = Fake::new(1);
    let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
    agent.ask("1").await;
    let reply = agent.hear().await;
    assert_eq!(
        reply,
        json!({ "type": "model_reply", "id": "1", "text": "an answer",
            "usage": { "input_tokens": 10, "output_tokens": 5, "estimated": false } })
    );
    agent.say(r#"{"type":"finished","ok":true}"#).await;
    let (end, tally) = agent.ended().await;
    assert_eq!(end, End::Finished { ok: true });
    assert_eq!((tally.calls, tally.input_tokens, tally.output_tokens), (1, 10, 5));
    assert!(tally.bytes_in > 0 && tally.bytes_out > 0);
    assert_eq!(gate.asked(), 1);
}

#[tokio::test]
async fn any_other_line_ends_the_run() {
    for line in [
        r#"{"type":"run_command","command":"x"}"#,
        r#"{"type":"stop"}"#,
        r#"{"type":"finished","ok":true,"token":"x"}"#,
        r#"{"type":"progress"}"#,
        r#"{"type":"progress","type":"finished","text":"x"}"#,
        r#"{"type":"model_call","id":"","messages":[]}"#,
        r#"{"type":"model_call","id":"1","messages":[],"max_tokens":0}"#,
        r#"{"type":"model_call","id":"1","messages":[{"role":"owner","content":"x"}]}"#,
        r#"{"type":"model_call","id":"1","messages":[{"role":"user","content":"x","name":"y"}]}"#,
        r#"{"type":"model_call","id":"1","messages":[],"tools":[{"name":"t","parameters":"{"}]}"#,
        r#"{"type":"model_call","id":"1","messages":[],"tools":[{"name":"t","parameters":{}}]}"#,
        "not json",
        "",
    ] {
        let gate = Fake::new(1);
        let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
        agent.say(line).await;
        assert_eq!(agent.hear().await, json!({ "type": "stop" }), "{line}");
        assert_eq!(agent.ended().await.0, End::Unreadable, "{line}");
        assert_eq!(gate.asked(), 0, "{line}");
    }
}

#[tokio::test]
async fn a_call_cannot_say_where_it_goes() {
    for field in ["provider", "model", "model_id", "endpoint", "privacy_class", "api_key"] {
        let gate = Fake::new(1);
        let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
        let mut asked = call("1");
        asked[field] = json!("x");
        agent.say(&asked.to_string()).await;
        assert_eq!(agent.ended().await.0, End::Unreadable, "{field}");
        assert_eq!(gate.asked(), 0, "{field}");
    }
}

#[tokio::test]
async fn a_line_over_the_limit_ends_the_run() {
    let gate = Fake::new(1);
    let mut agent = Agent::ready(gate, Limits::default()).await;
    let long = "x".repeat(MAX_LINE_BYTES);
    // A line of exactly the limit is still taken.
    let fits = format!(r#"{{"type":"progress","text":"{}"}}"#, &long[..MAX_LINE_BYTES - 29]);
    assert_eq!(fits.len(), MAX_LINE_BYTES);
    agent.say(&fits).await;
    agent.say(&format!("{long}x")).await;
    assert_eq!(agent.hear().await, json!({ "type": "stop" }));
    assert_eq!(agent.progress.lock().unwrap().len(), 1);
    assert_eq!(agent.ended().await.0, End::Unreadable);
}

#[tokio::test]
async fn a_call_past_the_limit_never_reaches_the_gate() {
    let gate = Fake::new(10);
    let mut agent = Agent::ready(gate.clone(), calls(2)).await;
    for id in ["1", "2"] {
        agent.ask(id).await;
        assert_eq!(agent.hear().await["type"], "model_reply");
    }
    let why = "This run has made all 2 model calls it was allowed.";
    for id in ["3", "4", "5"] {
        agent.ask(id).await;
        let refused = json!({ "type": "model_refused", "id": id, "cause": "limit", "reason": why });
        assert_eq!(agent.hear().await, refused);
    }
    assert_eq!(agent.hear().await, json!({ "type": "stop" }));
    let (end, tally) = agent.ended().await;
    assert_eq!(end, End::Refused(Refusal { cause: Cause::Limit, reason: why.into() }));
    assert_eq!((tally.calls, tally.calls_without_answer, gate.asked()), (2, 0, 2));
}

#[tokio::test]
async fn used_up_tokens_stop_further_calls() {
    let gate = Fake::new(10);
    let limits = Limits::chosen(None, None, Some(20), None);
    let mut agent = Agent::ready(gate.clone(), limits).await;
    for id in ["1", "2"] {
        agent.ask(id).await;
        assert_eq!(agent.hear().await["type"], "model_reply");
    }
    agent.ask("3").await;
    assert_eq!(agent.hear().await["reason"], "This run has used all 20 tokens it was allowed.");
    // The gate is told what is left, and no reply is asked for beyond it.
    let asked: Vec<(u64, u32)> =
        gate.asked.lock().unwrap().iter().map(|c| (c.tokens_left, c.max_tokens)).collect();
    assert_eq!(asked, [(20, 20), (5, 5)]);
}

#[tokio::test]
async fn a_call_without_an_answer_is_counted_as_one() {
    // The run ends while the gate still works on the call.
    for line in [Some(r#"{"type":"finished","ok":true}"#), None] {
        let gate = Fake::new(0);
        let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
        agent.ask("1").await;
        gate.inside(true).await;
        match line {
            Some(line) => agent.say(line).await,
            None => agent.to.shutdown().await.unwrap(),
        }
        let (_, tally) = agent.ended().await;
        assert_eq!((tally.calls, tally.calls_without_answer), (1, 1), "{line:?}");
    }
    // A refusal by a rule spends nothing; an engine that fails may have.
    for (cause, without) in [(Cause::Policy, 0), (Cause::EngineFailed, 1)] {
        let gate = Fake::new(1);
        *gate.refuse.lock().unwrap() = Some(Refusal { cause, reason: "why".into() });
        let mut agent = Agent::ready(gate, Limits::default()).await;
        agent.ask("1").await;
        assert_eq!(agent.hear().await["cause"], cause.as_str());
        agent.say(r#"{"type":"finished","ok":true}"#).await;
        assert_eq!(agent.ended().await.1.calls_without_answer, without, "{cause:?}");
    }
}

#[tokio::test]
async fn tool_parameters_reach_the_gate_as_written() {
    let gate = Fake::new(1);
    let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
    let parameters = r#"{ "a": 1, "a": 2 }"#;
    let mut asked = call("1");
    asked["tools"] = json!([{ "name": "t", "parameters": parameters }]);
    agent.say(&asked.to_string()).await;
    agent.hear().await;
    assert_eq!(gate.asked.lock().unwrap()[0].tools[0].parameters, parameters);
}

#[tokio::test]
async fn more_bytes_than_a_run_may_send_end_it() {
    let gate = Fake::new(0);
    let limits = Limits { bytes: 400, ..Limits::default() };
    let mut agent = Agent::ready(gate, limits).await;
    // One such line fits in the run, two do not.
    let line = json!({ "type": "progress", "text": "x".repeat(200) }).to_string();
    agent.say(&line).await;
    agent.say(&line).await;
    assert_eq!(agent.hear().await, json!({ "type": "stop" }));
    assert_eq!(agent.progress.lock().unwrap().len(), 1);
    assert_eq!(agent.ended().await.0, End::TooMuch);
}

#[tokio::test]
async fn a_time_too_far_to_reckon_ends_the_run_and_does_not_panic() {
    let limits = Limits { time: Duration::MAX, ..Limits::default() };
    let agent = Agent::start(Fake::new(0), limits);
    assert_eq!(agent.ended().await.0, End::TimeLimit);
}

#[tokio::test]
async fn refusals_end_the_run_only_when_they_follow_each_other() {
    let gate = Fake::new(10);
    let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
    for (n, refused) in [true, true, false, true, true, true].into_iter().enumerate() {
        *gate.refuse.lock().unwrap() = refused.then(|| policy("Local Only is on."));
        agent.ask(&n.to_string()).await;
        let want = if refused { "model_refused" } else { "model_reply" };
        assert_eq!(agent.hear().await["type"], want, "{n}");
    }
    assert_eq!(agent.ended().await.0, End::Refused(policy("Local Only is on.")));
}

#[tokio::test]
async fn a_second_call_while_one_is_answered_is_refused() {
    let gate = Fake::new(0);
    let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
    agent.ask("1").await;
    agent.ask("2").await;
    let refused = agent.hear().await;
    assert_eq!(
        refused,
        json!({ "type": "model_refused", "id": "2", "cause": "one_at_a_time",
            "reason": ONE_AT_A_TIME })
    );
    gate.may.add_permits(1);
    assert_eq!(agent.hear().await["id"], "1");
    assert_eq!(gate.asked(), 1);
}

#[tokio::test]
async fn a_reply_length_is_lowered_and_never_raised() {
    let gate = Fake::new(10);
    let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
    for max_tokens in [json!(1_000_000), json!(7), Value::Null] {
        let mut asked = call("1");
        asked["max_tokens"] = max_tokens;
        agent.say(&asked.to_string()).await;
        agent.hear().await;
    }
    let sent: Vec<u32> = gate.asked.lock().unwrap().iter().map(|c| c.max_tokens).collect();
    assert_eq!(sent, [DEFAULT_REPLY_TOKENS, 7, DEFAULT_REPLY_TOKENS]);
}

#[tokio::test]
async fn stopping_drops_the_call_being_answered() {
    let gate = Fake::new(0);
    let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
    agent.ask("1").await;
    gate.inside(true).await;
    agent.stop.send_replace(true);
    assert_eq!(agent.hear().await, json!({ "type": "stop" }));
    gate.inside(false).await;
    let (end, tally) = agent.ended().await;
    assert_eq!(end, End::Stopped);
    assert_eq!((tally.calls, tally.calls_without_answer, tally.input_tokens), (1, 1, 0));
}

#[tokio::test]
async fn after_a_stop_no_call_reaches_the_gate() {
    let gate = Fake::new(1);
    let mut agent = Agent::ready(gate.clone(), Limits::default()).await;
    agent.stop.send_replace(true);
    agent.ask("1").await;
    assert_eq!(agent.hear().await, json!({ "type": "stop" }));
    assert_eq!(agent.ended().await.0, End::Stopped);
    assert_eq!(gate.asked(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_time_limit_ends_a_run_whatever_it_is_doing() {
    for in_a_call in [false, true] {
        let gate = Fake::new(0);
        let (to, theirs) = duplex(1024);
        let (ours, _from) = duplex(1024);
        let (_stop, stopped) = watch::channel(false);
        let mut to = to;
        if in_a_call {
            let line = format!("{}\n", call("1"));
            to.write_all(line.as_bytes()).await.unwrap();
        }
        let began = Instant::now();
        let from = BufReader::new(theirs);
        let limits = Limits::chosen(Some(1), None, None, None);
        let (end, _) = run(from, ours, "t", false, limits, &gate, stopped, |_| {}).await;
        assert_eq!(end, End::TimeLimit);
        // The stopped clock moves only to the next timer, which is the limit.
        assert_eq!(began.elapsed().as_secs(), 60);
        assert_eq!(gate.asked(), usize::from(in_a_call));
    }
}

#[tokio::test]
async fn a_pipe_that_ends_ends_the_run() {
    let gate = Fake::new(0);
    let mut agent = Agent::ready(gate, Limits::default()).await;
    agent.to.shutdown().await.unwrap();
    assert_eq!(agent.ended().await.0, End::Closed);
}

#[tokio::test]
async fn a_progress_line_is_cut_and_cleaned() {
    let gate = Fake::new(0);
    let mut agent = Agent::ready(gate, Limits::default()).await;
    let text = format!("a\u{1b}\n\u{202e}{}", "b".repeat(MAX_PROGRESS_CHARS * 2));
    agent.say(&json!({ "type": "progress", "text": text }).to_string()).await;
    agent.say(r#"{"type":"finished","ok":false}"#).await;
    let shown = agent.progress.clone();
    assert_eq!(agent.ended().await.0, End::Finished { ok: false });
    let shown = shown.lock().unwrap();
    assert_eq!(*shown, [format!("a{}", "b".repeat(MAX_PROGRESS_CHARS - 1))]);
}

#[test]
fn a_run_never_gets_more_than_the_most() {
    let usual = Limits::default();
    assert_eq!(
        (usual.time.as_secs(), usual.calls, usual.tokens, usual.reply_tokens),
        (30 * 60, 40, 1_000_000, 4_096)
    );
    let most =
        Limits::chosen(Some(u64::MAX), Some(u32::MAX), Some(u64::MAX), Some(u32::MAX));
    assert_eq!(
        (most.time.as_secs(), most.calls, most.tokens, most.reply_tokens),
        (4 * 3600, 200, 5_000_000, 5_000_000)
    );
    let low = Limits::chosen(Some(1), Some(1), Some(1), Some(0));
    assert_eq!((low.time.as_secs(), low.calls, low.tokens, low.reply_tokens), (60, 1, 1, 1));
}
