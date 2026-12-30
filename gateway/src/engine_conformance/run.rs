//! One check run: the requests one after another, saved as they are answered.

use super::checks::{self, Check, Outcome, Verdict};
use super::store::{self, CheckResult, State};
use crate::db::Database;
use crate::engine_host::ask::{self, Lost, Server};
use crate::engine_host::Host;
use crate::model_integrity;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// For one request and its whole answer.
    pub time: Duration,
    /// Bytes of one answer.
    pub answer: usize,
    /// The wait after a failed request before the server is looked at again.
    pub settle: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self { time: Duration::from_secs(180), answer: 1024 * 1024, settle: Duration::from_millis(500) }
    }
}

pub(super) struct Active {
    pub id: String,
    pub cancel: watch::Sender<bool>,
}

/// At most one run at a time.
pub(super) type Slot = Arc<Mutex<Option<Active>>>;

/// May TOOL still send to this model? The same check as before a chat, with
/// its reason when not.
pub(super) fn may_send(db: &Database, server: &Server) -> Result<(), String> {
    model_integrity::gate_chat_request(db, "engine_check", &[&server.model_name])
}

/// What a row says when that check refused.
pub(super) const REFUSED: &str = "TOOL's check before sending refused this model, so nothing was sent.";

/// The same, when it refused between the two pictures of one try.
const REFUSED_MIDWAY: &str =
    "TOOL's check before sending refused this model after the first picture was sent, so the second was not.";

/// Frees the slot however the run ends.
struct Free(Slot);

impl Drop for Free {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub(super) struct Run {
    pub db: Database,
    pub host: Host,
    pub server: Server,
    pub id: String,
    pub limits: Limits,
    pub cancel: watch::Receiver<bool>,
}

/// Why nothing more is sent.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stop {
    Cancelled,
    ServerGone,
    FileRefused,
}

impl Stop {
    fn state(self) -> State {
        match self {
            Stop::Cancelled => State::Cancelled,
            Stop::ServerGone | Stop::FileRefused => State::EndedEarly,
        }
    }

    /// For the check it happened at.
    fn during(self) -> &'static str {
        match self {
            Stop::Cancelled => "Cancelled during this check.",
            Stop::ServerGone => "The server stopped during this check.",
            Stop::FileRefused => REFUSED,
        }
    }

    /// For the checks after it.
    fn after(self) -> &'static str {
        match self {
            Stop::Cancelled => "Cancelled before this check.",
            Stop::ServerGone => "The server stopped before this check.",
            Stop::FileRefused => REFUSED,
        }
    }
}

enum Tried {
    /// `failed`: the engine answered with a status of 500 or more.
    Answered { verdict: Verdict, failed: bool },
    Stopped { why: Stop, sent: bool },
}

impl Run {
    pub(super) async fn go(mut self, slot: Slot) {
        let _free = Free(slot);
        let mut results = Vec::new();
        let mut stopped: Option<Stop> = None;
        for check in checks::ALL {
            let result = match stopped {
                Some(why) => unsent(check, why.after()),
                None => {
                    let (result, why) = self.check(check).await;
                    stopped = why;
                    result
                }
            };
            results.push(result);
            self.save(&results, State::Running);
        }
        self.save(&results, stopped.map_or(State::Done, Stop::state));
    }

    fn save(&self, results: &[CheckResult], state: State) {
        if let Err(e) = store::save(&self.db, &self.id, results, state) {
            tracing::warn!(error = %e, "could not save the engine check");
        }
    }

    /// The result, and why the run ends here if it does.
    async fn check(&mut self, check: Check) -> (CheckResult, Option<Stop>) {
        if check == Check::ContextFloor64k {
            return self.check_context_floor().await;
        }
        let (first, failed) = match self.try_once(check).await {
            Tried::Answered { verdict, failed } => (verdict, failed),
            Tried::Stopped { why, sent } => {
                let note = if sent && why == Stop::FileRefused { REFUSED_MIDWAY } else { why.during() };
                let verdict = checks::untested(note);
                return (result(check, verdict, u8::from(sent), false), Some(why));
            }
        };
        if !matches!(first.outcome, Outcome::DoesNotWork | Outcome::NotSupported) {
            return (result(check, first, 1, false), None);
        }
        match self.try_once(check).await {
            Tried::Answered { verdict: second, .. } => {
                let differed = first.outcome != second.outcome;
                let shown = if second.outcome == Outcome::Works { second } else { first };
                (result(check, shown, 2, differed), None)
            }
            Tried::Stopped { why, sent } => {
                // A failure of a server that was going down says nothing about
                // the model. Otherwise what the first try found stands.
                let verdict = if failed && why == Stop::ServerGone { checks::untested(why.during()) } else { first };
                (result(check, verdict, 1 + u8::from(sent), false), Some(why))
            }
        }
    }

    /// One try: every request of the check, up to the first that does not pass.
    async fn try_once(&mut self, check: Check) -> Tried {
        let mut passed = Tried::Answered { verdict: checks::untested("TOOL does not test this."), failed: false };
        for (at, (to, body)) in check.requests().into_iter().enumerate() {
            // Whether an earlier request of this try went out.
            let before = at > 0;
            if *self.cancel.borrow() {
                return Tried::Stopped { why: Stop::Cancelled, sent: before };
            }
            if may_send(&self.db, &self.server).is_err() {
                return Tried::Stopped { why: Stop::FileRefused, sent: before };
            }
            let Limits { time, answer: cap, settle } = self.limits;
            let answer = ask::ask(&self.host, &self.server, to, body, time, cap, settle);
            let tried = tokio::select! {
                biased;
                _ = self.cancel.wait_for(|stop| *stop) => Tried::Stopped { why: Stop::Cancelled, sent: true },
                answer = answer => match answer {
                    Err(Lost::Gone { sent }) => Tried::Stopped { why: Stop::ServerGone, sent: sent || before },
                    Err(why) => Tried::Answered { verdict: checks::lost(why), failed: false },
                    Ok(reply) => Tried::Answered { verdict: checks::judge_at(check, at, &reply), failed: reply.status >= 500 },
                },
            };
            if !matches!(&tried, Tried::Answered { verdict, .. } if verdict.outcome == Outcome::Works) {
                return tried;
            }
            passed = tried;
        }
        passed
    }

    async fn check_context_floor(&mut self) -> (CheckResult, Option<Stop>) {
        if *self.cancel.borrow() {
            return (
                result(Check::ContextFloor64k, checks::untested(Stop::Cancelled.during()), 0, false),
                Some(Stop::Cancelled),
            );
        }
        if may_send(&self.db, &self.server).is_err() {
            return (
                result(Check::ContextFloor64k, checks::untested(Stop::FileRefused.during()), 0, false),
                Some(Stop::FileRefused),
            );
        }
        let same_server = |current: &Server| {
            current.sha256 == self.server.sha256
                && current.program == self.server.program
                && store::settings_of(current) == store::settings_of(&self.server)
        };
        if !ask::server(&self.host).is_some_and(|current| same_server(&current)) {
            return (
                result(Check::ContextFloor64k, checks::untested(Stop::ServerGone.during()), 0, false),
                Some(Stop::ServerGone),
            );
        }
        let status = tokio::select! {
            biased;
            _ = self.cancel.wait_for(|stop| *stop) => {
                return (
                    result(Check::ContextFloor64k, checks::untested(Stop::Cancelled.during()), 0, false),
                    Some(Stop::Cancelled),
                );
            }
            status = self.host.status() => status,
        };
        if status.state != crate::engine_host::Phase::Ready
            || !ask::server(&self.host).is_some_and(|current| same_server(&current))
        {
            return (
                result(Check::ContextFloor64k, checks::untested(Stop::ServerGone.during()), 0, false),
                Some(Stop::ServerGone),
            );
        }
        let verdict = checks::judge_context_floor(status.metrics.context_per_slot);
        (result(Check::ContextFloor64k, verdict, 1, false), None)
    }
}

fn result(check: Check, verdict: Verdict, tries: u8, differed: bool) -> CheckResult {
    CheckResult { check: check.id().into(), outcome: verdict.outcome, note: verdict.note, tries, differed }
}

/// A check for which nothing was sent.
fn unsent(check: Check, why: &str) -> CheckResult {
    result(check, checks::untested(why), 0, false)
}
