//! Runs one outside agent program at a time (#31): its record, its pipes, its
//! ends and what can be read about it.
//!
//! The task and the program's progress lines are never stored. The newest
//! lines are in memory until the next run starts or the gateway ends.
#![cfg_attr(not(test), allow(dead_code))] // Only tests call this until the routes exist.

use crate::agents::channel::{self, Gate, Seen, Tally};
use crate::agents::model_gate::ModelGate;
use crate::agents::runs::{self, Ended, NewRun, Outcome, Started};
use crate::db::Database;
use anyhow::Result;
use futures_util::FutureExt;
use std::collections::VecDeque;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::sync::{oneshot, watch};
use tokio::time::timeout;

/// How long the answer to "end the program" is waited for before the end is
/// recorded as not confirmed.
const END_WAIT: Duration = Duration::from_secs(10);
const MOST_LINES: usize = 100;
const MOST_LINE_CHARS: usize = 500;
/// The most runs in one list.
const LISTED: usize = 100;
const BUSY: &str = "An outside agent is already running. TOOL runs one at a time.";
const NOT_OVER: &str =
    "The last outside agent is not confirmed as ended, so TOOL starts no other yet.";

/// Starts one prepared program. The real one is the OS sandbox with
/// confinement required; there is none here that runs a program without it.
pub trait Launcher: Send + 'static {
    /// Returns once the program has started or has not. `Err`: nothing runs.
    fn launch(self) -> impl Future<Output = Result<Launched, String>> + Send;
}

/// A program that has started.
pub struct Launched {
    /// What the program writes.
    pub output: Box<dyn AsyncRead + Send + Unpin>,
    /// What the program reads.
    pub input: Box<dyn AsyncWrite + Send + Unpin>,
    /// Asks for the end of the program and of all it started. Dropping it asks
    /// too.
    pub end: oneshot::Sender<()>,
    /// Resolves when the program has ended, or when that cannot be found out.
    pub ended: Pin<Box<dyn Future<Output = Ending> + Send>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// `None`: it gave no exit code.
    Exited(Option<i32>),
    Unconfirmed,
}

/// A gate that also knows what its run has cost.
pub trait RunGate: Gate + 'static {
    fn cost_usd(&self) -> Option<f64>;
}

impl RunGate for ModelGate {
    fn cost_usd(&self) -> Option<f64> {
        ModelGate::cost_usd(self)
    }
}

/// The run that is going, or the last one.
struct Live {
    id: String,
    stop: watch::Sender<bool>,
    tally: Tally,
    lines: VecDeque<String>,
    /// Its end is in the table.
    recorded: bool,
    /// Its program may still run, so no other run starts.
    busy: bool,
}

type Slot = Arc<Mutex<Option<Live>>>;

fn lock(slot: &Slot) -> MutexGuard<'_, Option<Live>> {
    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Gives the place back when the run's task ends, a panic included, unless
/// `held`.
struct Place {
    slot: Slot,
    /// A program may still run: so from the start until the launcher says that
    /// nothing was started or that it has ended.
    held: bool,
}

impl Place {
    fn change(&self, change: impl FnOnce(&mut Live)) {
        if let Some(live) = lock(&self.slot).as_mut() {
            change(live);
        }
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let held = self.held;
        self.change(|live| (live.recorded, live.busy) = (true, held));
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub id: String,
    pub run: runs::Run,
    /// Only a recorded end with its time counts. A run that may still be
    /// going, here or in another gateway process, is not ended.
    pub ended: bool,
    /// Of the newest run of this process only.
    pub progress: Vec<String>,
}

#[derive(Clone)]
pub struct RunManager {
    db: Database,
    slot: Slot,
}

impl RunManager {
    pub fn new(db: Database) -> Self {
        RunManager { db, slot: Slot::default() }
    }

    /// Record a run and have it go in a task of its own. `Err`: nothing is
    /// launched.
    pub fn start<L: Launcher, G: RunGate>(
        &self,
        actor: &str,
        new: &NewRun<'_>,
        task: String,
        launcher: L,
        gate: Arc<G>,
    ) -> Result<String, String> {
        let mut slot = lock(&self.slot);
        if let Some(live) = slot.as_ref().filter(|live| live.busy) {
            return Err(if live.recorded { NOT_OVER } else { BUSY }.into());
        }
        let started = runs::start(&self.db, actor, new)?;
        let id = started.id().to_string();
        let (stop, stopped) = watch::channel(false);
        *slot = Some(Live {
            id: id.clone(),
            stop,
            tally: Tally::default(),
            lines: VecDeque::new(),
            recorded: false,
            busy: true,
        });
        drop(slot);
        let place = Place { slot: self.slot.clone(), held: true };
        let limits = new.limits;
        tokio::spawn(async move {
            // Dropped in the other order: the record first, then the place.
            let mut place = place;
            let started = started;
            let mut program = match launcher.launch().await {
                Ok(program) => program,
                Err(why) => {
                    tracing::warn!(cause = %why, "An outside agent program was not started.");
                    let outcome = outcome(Ended::NeverStarted, Tally::default(), &*gate, None);
                    finish(started, &outcome);
                    place.held = false;
                    return;
                }
            };
            let from = BufReader::new(program.output);
            let seen = |seen: Seen<'_>| keep(&place, &started, seen);
            let talk =
                channel::run(from, program.input, &task, false, limits, &*gate, stopped, seen);
            // A panic still leaves the program to be ended and a record.
            let talked = AssertUnwindSafe(talk).catch_unwind().await;
            // Nobody listening means it has ended.
            let _ = program.end.send(());
            let ending = timeout(END_WAIT, &mut program.ended).await;
            let (ended, tally) = match talked {
                Ok((end, tally)) => (Ended::from(&end), tally),
                Err(_) => {
                    let tally = lock(&place.slot).as_ref().map(|live| live.tally);
                    (Ended::Failed, tally.unwrap_or_default())
                }
            };
            let (ended, exit_code) = match ending {
                Ok(Ending::Exited(code)) => (ended, code),
                Ok(Ending::Unconfirmed) | Err(_) => {
                    tracing::warn!(
                        cause = ended.as_str(),
                        "An outside agent's program could not be confirmed as ended."
                    );
                    (Ended::Unconfirmed, None)
                }
            };
            finish(started, &outcome(ended, tally, &*gate, exit_code));
            place.change(|live| live.recorded = true);
            // An answer that is only late still gives the place back.
            let last = match ending {
                Ok(answer) => answer,
                Err(_) => program.ended.await,
            };
            place.held = last == Ending::Unconfirmed;
        });
        Ok(id)
    }

    /// Ask the run to stop. `false`: it is not a run going here.
    pub fn stop(&self, id: &str) -> bool {
        match lock(&self.slot).as_ref() {
            Some(live) if live.id == id && !live.recorded => {
                live.stop.send_replace(true);
                true
            }
            _ => false,
        }
    }

    /// The newest runs, newest first.
    pub fn list(&self) -> Result<Vec<View>> {
        let rows = runs::list(&self.db, LISTED)?;
        Ok(rows.into_iter().map(|(id, run)| self.view(id, run)).collect())
    }

    pub fn one(&self, id: &str) -> Result<Option<View>> {
        Ok(runs::get(&self.db, id)?.map(|run| self.view(id.to_string(), run)))
    }

    /// A run going here is as memory has it, whatever its row says.
    fn view(&self, id: String, mut run: runs::Run) -> View {
        let mut progress = Vec::new();
        if let Some(live) = lock(&self.slot).as_ref().filter(|live| live.id == id) {
            progress = live.lines.iter().cloned().collect();
            if !live.recorded {
                (run.state, run.ended_at, run.tally) = ("running".into(), None, live.tally);
            }
        }
        let ended = run.ended_at.is_some();
        View { id, run, ended, progress }
    }
}

fn keep(place: &Place, started: &Started, seen: Seen<'_>) {
    match seen {
        Seen::Progress(text) => {
            let line: String = text.chars().take(MOST_LINE_CHARS).collect();
            place.change(|live| {
                if live.lines.len() >= MOST_LINES {
                    live.lines.pop_front();
                }
                live.lines.push_back(line);
            });
        }
        Seen::Counted(tally) => {
            place.change(|live| live.tally = tally);
            if let Err(e) = started.count(&tally) {
                tracing::warn!(cause = %e, "The counts of an outside agent's run were not recorded.");
            }
        }
    }
}

fn outcome<G: RunGate>(ended: Ended, tally: Tally, gate: &G, exit_code: Option<i32>) -> Outcome {
    Outcome { ended, tally, cost_usd: gate.cost_usd(), exit_code, changed_files: None }
}

fn finish(started: Started, outcome: &Outcome) {
    if let Err(e) = started.finish(outcome) {
        tracing::warn!(cause = %e, "The end of an outside agent's run was not recorded.");
    }
}

#[cfg(test)]
mod tests;
