//! The pipe between an outside agent program and the gateway (#31): one JSON
//! object per line, each way.
//!
//! The program can ask for the run's model, say what it is doing and say it is
//! done. Nothing else is taken: a line of any other shape, or with a field not
//! listed here, ends the run. Which provider and model answer is the gate's
//! business; no line can name them. The limits are the gateway's.
//!
//! Nothing here starts a program or opens a port. The caller hands over the two
//! ends of a pipe, and ends the program once [`run`] has returned.
#![cfg_attr(not(test), allow(dead_code))] // Only tests call this until the run manager exists.

use crate::pr_feedback::classify::is_hidden;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::watch;
use tokio::time::{sleep_until, timeout, Instant};

/// The longest line taken from the program, without its line end.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// The most lines taken in one run.
pub const MAX_LINES: u32 = 100_000;
/// The most bytes of one run, both ways together.
pub const MAX_RUN_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_ID_BYTES: usize = 128;
/// A progress line is cut to this many characters.
pub const MAX_PROGRESS_CHARS: usize = 2_000;
/// This many model calls refused one after another end the run.
pub const REFUSED_IN_A_ROW: u32 = 3;

const DEFAULT_MINUTES: u64 = 30;
const MOST_MINUTES: u64 = 4 * 60;
const DEFAULT_CALLS: u32 = 40;
const MOST_CALLS: u32 = 200;
const DEFAULT_TOKENS: u64 = 1_000_000;
const MOST_TOKENS: u64 = 5_000_000;
const DEFAULT_REPLY_TOKENS: u32 = 4_096;
/// How long the program has to take the word to stop.
const LAST_WORD: Duration = Duration::from_secs(2);

const ONE_AT_A_TIME: &str = "TOOL answers one model call at a time.";

/// The limits of one run. Made by [`Limits::chosen`], so none is above the most.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    time: Duration,
    /// Model calls in the whole run.
    calls: u32,
    /// Tokens in and out in the whole run. No new call is made once they are
    /// used up; one under way can go over by what it takes in.
    tokens: u64,
    /// Tokens of one reply.
    reply_tokens: u32,
    /// Bytes both ways.
    bytes: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits::chosen(None, None, None, None)
    }
}

impl Limits {
    /// What was asked for, never above the most a run may have. Not asked: the
    /// usual figure.
    pub fn chosen(
        minutes: Option<u64>,
        calls: Option<u32>,
        tokens: Option<u64>,
        reply_tokens: Option<u32>,
    ) -> Self {
        let minutes = minutes.unwrap_or(DEFAULT_MINUTES).min(MOST_MINUTES);
        let most_reply = u32::try_from(MOST_TOKENS).unwrap_or(u32::MAX);
        Limits {
            time: Duration::from_secs(minutes * 60),
            calls: calls.unwrap_or(DEFAULT_CALLS).min(MOST_CALLS),
            tokens: tokens.unwrap_or(DEFAULT_TOKENS).min(MOST_TOKENS),
            reply_tokens: reply_tokens.unwrap_or(DEFAULT_REPLY_TOKENS).clamp(1, most_reply),
            bytes: MAX_RUN_BYTES,
        }
    }

    pub fn time(&self) -> Duration {
        self.time
    }

    pub fn calls(&self) -> u32 {
        self.calls
    }

    pub fn tokens(&self) -> u64 {
        self.tokens
    }

    pub fn reply_tokens(&self) -> u32 {
        self.reply_tokens
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// On an assistant message: the calls it made.
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    /// On a tool message: the call it answers.
    #[serde(default)]
    pub tool_call_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    /// JSON, kept as the text the program wrote. Checked to be JSON and no more.
    pub parameters: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// The provider did not report them.
    pub estimated: bool,
}

/// One model call, as the gate gets it.
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub messages: Vec<Message>,
    pub tools: Vec<Tool>,
    pub max_tokens: u32,
    /// What is left of the run's tokens. The gate refuses a call that would
    /// not fit.
    pub tokens_left: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub text: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
}

/// Why a call was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Cause {
    /// A limit of the run or of the owner.
    Limit,
    OneAtATime,
    /// A rule of the gateway: privacy, the model file, permission to pay.
    Policy,
    /// The call was made and gave no answer.
    EngineFailed,
}

impl Cause {
    pub fn as_str(self) -> &'static str {
        match self {
            Cause::Limit => "limit",
            Cause::OneAtATime => "one_at_a_time",
            Cause::Policy => "policy",
            Cause::EngineFailed => "engine_failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub cause: Cause,
    /// The sentence the owner is shown too.
    pub reason: String,
}

/// What answers the model calls of one run, with its provider and model fixed.
///
/// Everything in a [`Call`] is unchecked text from inside the sandbox. A gate
/// that answers in text only refuses, by name, a call that has tools, tool
/// calls or a tool result.
pub trait Gate: Send + Sync {
    /// The future is dropped without finishing when the run ends first: at a
    /// stop, at the time limit, when the program says it is done or goes away.
    fn call(&self, call: Call) -> impl Future<Output = Result<Reply, Refusal>> + Send;
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum FromAgent {
    ModelCall {
        id: String,
        messages: Vec<Message>,
        #[serde(default)]
        tools: Vec<Tool>,
        #[serde(default)]
        max_tokens: Option<u32>,
    },
    Progress {
        text: String,
    },
    Finished {
        ok: bool,
    },
}

#[derive(Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ToAgent<'a> {
    Task {
        text: &'a str,
        resume: bool,
    },
    ModelReply {
        id: &'a str,
        text: &'a str,
        #[serde(skip_serializing_if = "<[ToolCall]>::is_empty")]
        tool_calls: &'a [ToolCall],
        usage: Usage,
    },
    ModelRefused {
        id: &'a str,
        cause: Cause,
        reason: &'a str,
    },
    Stop,
}

/// The counts of a run. No text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tally {
    /// Model calls handed to the gate.
    pub calls: u32,
    /// Of those, the ones with no answer: dropped as the run ended, or failed.
    /// Their tokens are not known, so the counts of tokens do not hold them.
    pub calls_without_answer: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Some of the tokens are estimates.
    pub estimated: bool,
    /// Bytes taken from and handed to the program.
    pub bytes_in: u64,
    pub bytes_out: u64,
}

/// Told while a run goes on.
#[derive(Debug, PartialEq)]
pub enum Seen<'a> {
    /// For the owner's screen. Not to be stored.
    Progress(&'a str),
    Counted(Tally),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum End {
    /// The program said it is done.
    Finished { ok: bool },
    /// The pipe ended without that.
    Closed,
    /// The program sent something TOOL could not read.
    Unreadable,
    /// The program sent more lines or bytes than a run may.
    TooMuch,
    TimeLimit,
    /// Model calls were refused one after another; the last refusal.
    Refused(Refusal),
    /// The caller's stop signal.
    Stopped,
}

/// Lines from the program, none longer than the limit. Dropping a read keeps
/// what has come so far.
struct Lines<R> {
    from: R,
    line: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> Lines<R> {
    async fn next(&mut self) -> Result<Vec<u8>, End> {
        loop {
            let come = self.from.fill_buf().await.map_err(|_| End::Closed)?;
            if come.is_empty() {
                return Err(End::Closed);
            }
            let end = come.iter().position(|b| *b == b'\n');
            let part = end.unwrap_or(come.len());
            if self.line.len() + part > MAX_LINE_BYTES {
                return Err(End::Unreadable);
            }
            self.line.extend_from_slice(&come[..part]);
            self.from.consume(part + usize::from(end.is_some()));
            if end.is_some() {
                return Ok(std::mem::take(&mut self.line));
            }
        }
    }
}

/// Resolves when the run has to end whatever the program does. A stop signal
/// nobody holds any more counts as given.
async fn halted(stop: &mut watch::Receiver<bool>, deadline: Instant) -> End {
    tokio::select! {
        biased;
        _ = async { let _ = stop.wait_for(|stop| *stop).await; } => End::Stopped,
        _ = sleep_until(deadline) => End::TimeLimit,
    }
}

struct Channel<R, W, S> {
    from: Lines<R>,
    to: W,
    stop: watch::Receiver<bool>,
    deadline: Instant,
    limits: Limits,
    tally: Tally,
    lines: u32,
    refused_in_a_row: u32,
    seen: S,
}

impl<R, W, S> Channel<R, W, S>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
    S: FnMut(Seen<'_>),
{
    async fn write(&mut self, frame: &ToAgent<'_>) -> Result<(), End> {
        let mut line = serde_json::to_vec(frame).map_err(|_| End::Closed)?;
        line.push(b'\n');
        self.to.write_all(&line).await.map_err(|_| End::Closed)?;
        self.to.flush().await.map_err(|_| End::Closed)?;
        self.tally.bytes_out += line.len() as u64;
        Ok(())
    }

    /// Write, unless the run has to end first.
    async fn send(&mut self, frame: &ToAgent<'_>) -> Result<(), End> {
        let (mut stop, deadline) = (self.stop.clone(), self.deadline);
        tokio::select! {
            biased;
            end = halted(&mut stop, deadline) => Err(end),
            written = self.write(frame) => written,
        }
    }

    async fn refuse(&mut self, id: &str, refusal: &Refusal) -> Result<(), End> {
        let (cause, reason) = (refusal.cause, refusal.reason.as_str());
        self.send(&ToAgent::ModelRefused { id, cause, reason }).await?;
        self.refused_in_a_row += 1;
        if self.refused_in_a_row >= REFUSED_IN_A_ROW {
            return Err(End::Refused(refusal.clone()));
        }
        Ok(())
    }

    /// One line from the program, checked and counted.
    fn take(&mut self, line: Result<Vec<u8>, End>) -> Result<FromAgent, End> {
        let line = line?;
        self.tally.bytes_in += line.len() as u64 + 1;
        self.lines += 1;
        let bytes = self.tally.bytes_in.saturating_add(self.tally.bytes_out);
        if self.lines > MAX_LINES || bytes > self.limits.bytes {
            return Err(End::TooMuch);
        }
        let frame: FromAgent = serde_json::from_slice(&line).map_err(|_| End::Unreadable)?;
        if let FromAgent::ModelCall { id, max_tokens, tools, .. } = &frame {
            let json = |text: &str| serde_json::from_str::<IgnoredAny>(text).is_ok();
            if id.is_empty()
                || id.len() > MAX_ID_BYTES
                || *max_tokens == Some(0)
                || !tools.iter().all(|tool| json(&tool.parameters))
            {
                return Err(End::Unreadable);
            }
        }
        Ok(frame)
    }

    fn progress(&mut self, text: &str) {
        let shown: String = text
            .chars()
            .filter(|c| !c.is_control() && !is_hidden(*c))
            .take(MAX_PROGRESS_CHARS)
            .collect();
        (self.seen)(Seen::Progress(&shown));
    }

    fn tokens_left(&self) -> u64 {
        let used = self.tally.input_tokens.saturating_add(self.tally.output_tokens);
        self.limits.tokens.saturating_sub(used)
    }

    /// Why no further call may be made, if so.
    fn used_up(&self) -> Option<Refusal> {
        let Limits { calls, tokens, .. } = self.limits;
        let reason = if self.tally.calls >= calls {
            format!("This run has made all {calls} model calls it was allowed.")
        } else if self.tokens_left() == 0 {
            format!("This run has used all {tokens} tokens it was allowed.")
        } else {
            return None;
        };
        Some(Refusal { cause: Cause::Limit, reason })
    }

    /// Hand one call to the gate. Meanwhile the program's lines are still read,
    /// and a second call is refused.
    async fn answer<G: Gate>(&mut self, gate: &G, id: String, call: Call) -> Result<(), End> {
        if let Some(no) = self.used_up() {
            return self.refuse(&id, &no).await;
        }
        // Without an answer until one comes, however the wait for it ends.
        self.tally.calls += 1;
        self.tally.calls_without_answer += 1;
        (self.seen)(Seen::Counted(self.tally));
        let mut answer = std::pin::pin!(gate.call(call));
        let answered = loop {
            let deadline = self.deadline;
            let line = tokio::select! {
                biased;
                end = halted(&mut self.stop, deadline) => return Err(end),
                answered = &mut answer => break answered,
                line = self.from.next() => line,
            };
            match self.take(line)? {
                FromAgent::ModelCall { id, .. } => {
                    let reason = ONE_AT_A_TIME.to_string();
                    let no = Refusal { cause: Cause::OneAtATime, reason };
                    self.refuse(&id, &no).await?;
                }
                FromAgent::Progress { text } => self.progress(&text),
                FromAgent::Finished { ok } => return Err(End::Finished { ok }),
            }
        };
        match answered {
            Ok(reply) => {
                let usage = reply.usage;
                self.tally.calls_without_answer -= 1;
                self.tally.input_tokens = self.tally.input_tokens.saturating_add(usage.input_tokens);
                self.tally.output_tokens = self.tally.output_tokens.saturating_add(usage.output_tokens);
                self.tally.estimated |= usage.estimated;
                self.refused_in_a_row = 0;
                (self.seen)(Seen::Counted(self.tally));
                let (text, tool_calls) = (&reply.text, &reply.tool_calls);
                self.send(&ToAgent::ModelReply { id: &id, text, tool_calls, usage }).await
            }
            Err(no) => {
                if no.cause != Cause::EngineFailed {
                    self.tally.calls_without_answer -= 1;
                }
                (self.seen)(Seen::Counted(self.tally));
                self.refuse(&id, &no).await
            }
        }
    }

    async fn serve<G: Gate>(&mut self, gate: &G, task: &str, resume: bool) -> Result<(), End> {
        self.send(&ToAgent::Task { text: task, resume }).await?;
        loop {
            let deadline = self.deadline;
            let line = tokio::select! {
                biased;
                end = halted(&mut self.stop, deadline) => return Err(end),
                line = self.from.next() => line,
            };
            match self.take(line)? {
                FromAgent::ModelCall { id, messages, tools, max_tokens } => {
                    let most = self.limits.reply_tokens;
                    let tokens_left = self.tokens_left();
                    let left = u32::try_from(tokens_left).unwrap_or(u32::MAX);
                    let max_tokens = max_tokens.map_or(most, |asked| asked.min(most)).min(left);
                    let call = Call { messages, tools, max_tokens, tokens_left };
                    self.answer(gate, id, call).await?;
                }
                FromAgent::Progress { text } => self.progress(&text),
                FromAgent::Finished { ok } => return Err(End::Finished { ok }),
            }
        }
    }
}

/// Serve one run until it ends, and say how it ended and what it used.
///
/// `from` is the program's output and `to` its input. `stop` set to true ends
/// the run, and so does dropping its sender.
#[allow(clippy::too_many_arguments)]
pub async fn run<R, W, G, S>(
    from: R,
    to: W,
    task: &str,
    resume: bool,
    limits: Limits,
    gate: &G,
    stop: watch::Receiver<bool>,
    seen: S,
) -> (End, Tally)
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin,
    G: Gate,
    S: FnMut(Seen<'_>),
{
    let mut channel = Channel {
        from: Lines { from, line: Vec::new() },
        to,
        stop,
        // A time too far to reckon ends the run at once.
        deadline: Instant::now().checked_add(limits.time).unwrap_or_else(Instant::now),
        limits,
        tally: Tally::default(),
        lines: 0,
        refused_in_a_row: 0,
        seen,
    };
    // `serve` only returns with the reason the run ended.
    let end = match channel.serve(gate, task, resume).await {
        Err(end) => end,
        Ok(()) => End::Closed,
    };
    if !matches!(end, End::Finished { .. } | End::Closed) {
        // Asked to end. The caller ends it whether it listens or not.
        let _ = timeout(LAST_WORD, channel.write(&ToAgent::Stop)).await;
    }
    (end, channel.tally)
}

#[cfg(test)]
mod tests;
