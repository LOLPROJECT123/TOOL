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
        if check.request().is_none() {
            return (unsent(check, "TOOL does not test pictures yet."), None);
        }
        let (first, failed) = match self.try_once(check).await {
            Tried::Answered { verdict, failed } => (verdict, failed),
            Tried::Stopped { why, sent } => {
                let verdict = checks::untested(why.during());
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

    async fn try_once(&mut self, check: Check) -> Tried {
        let Some((to, body)) = check.request() else {
            return Tried::Answered { verdict: checks::untested("TOOL does not test this."), failed: false };
        };
        if *self.cancel.borrow() {
            return Tried::Stopped { why: Stop::Cancelled, sent: false };
        }
        if may_send(&self.db, &self.server).is_err() {
            return Tried::Stopped { why: Stop::FileRefused, sent: false };
        }
        let Limits { time, answer: cap, settle } = self.limits;
        let answer = ask::ask(&self.host, &self.server, to, body, time, cap, settle);
        tokio::select! {
            biased;
            _ = self.cancel.wait_for(|stop| *stop) => Tried::Stopped { why: Stop::Cancelled, sent: true },
            answer = answer => match answer {
                Err(Lost::Gone { sent }) => Tried::Stopped { why: Stop::ServerGone, sent },
                Err(why) => Tried::Answered { verdict: checks::lost(why), failed: false },
                Ok(reply) => Tried::Answered { verdict: checks::judge(check, &reply), failed: reply.status >= 500 },
            },
        }
    }
}

fn result(check: Check, verdict: Verdict, tries: u8, differed: bool) -> CheckResult {
    CheckResult { check: check.id().into(), outcome: verdict.outcome, note: verdict.note, tries, differed }
}

/// A check for which nothing was sent.
fn unsent(check: Check, why: &str) -> CheckResult {
    result(check, checks::untested(why), 0, false)
}
