//! One measurement from start to end. A comparison restarts the server twice;
//! the old settings come back however the middle part ends. A start or stop by
//! anyone else always wins: the server is then left as it is.

use super::calls::{self, cancelled, Halt, Target};
use super::report::{self, Figures, Level, Round, Sample, Together, ROUNDS};
use super::{store, Measurer};
use crate::api::AppState;
use crate::engine_host::{self, ask, Phase, StartRequest, Status, Swapped};
use chrono::Utc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::SeqCst};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;

const POLL: Duration = Duration::from_millis(200);
const CHANGED: &str = "The server was stopped or restarted while measuring.";
const LEFT_ALONE: &str = "Someone else stopped or started the server during the comparison, so TOOL left it as it is \
    and did not start your old settings again. Restart on the server panel may use the changed setting; Start uses \
    what you choose there.";
const RESTORED: &str = "The old settings are running again.";
const NOT_READY: &str = "The server is not ready any more.";
const TOO_SMALL: &str = "Not measured: the context is too small.";
const NO_SLOTS: &str = "Not run: the server did not say how many slots it has.";
const ONE_SLOT: &str = "Not run: the server has 1 slot, so it answers one request at a time.";
/// Requests sent together; 1 is there to compare with. Never above the slots.
const LEVELS: [u32; 3] = [1, 2, 4];

/// What a measurement was started with.
pub(super) struct Plan {
    pub id: String,
    pub actor: String,
    /// The old choices, with the hash of the loaded file.
    pub old: StartRequest,
    /// The choices to compare with them.
    pub new: Option<StartRequest>,
    /// The host's count of starts and stops when the owner pressed the button.
    pub count: u64,
    /// Slot size B is expected to have, to give both sides one long prompt.
    pub new_per_slot: Option<u64>,
    /// Also measure several requests at once.
    pub together: bool,
}

/// Shared with the part that may end early, so that going back still knows what
/// happened.
struct Progress {
    count: AtomicU64,
    /// The server with the old settings was stopped for B.
    swapped: AtomicBool,
    /// Someone else started or stopped it.
    left_alone: AtomicBool,
}

struct Ctx {
    measurer: Measurer,
    state: AppState,
    plan: Plan,
    progress: Progress,
    /// Asks the server's figures, for the whole measurement.
    client: Option<reqwest::Client>,
}

impl Ctx {
    fn host(&self) -> Option<&engine_host::Host> {
        Some(&self.measurer.host)
    }

    fn step(&self, text: impl Into<String>) {
        self.measurer.step(&self.plan.id, text.into());
    }

    fn server_is_ours(&self) -> Result<(), Halt> {
        if engine_host::start_count(self.host()) != self.progress.count.load(SeqCst) {
            return Err(Halt::Failed(CHANGED.into()));
        }
        Ok(())
    }

    /// A failure after someone else's start or stop is told as that.
    fn told(&self, halt: Halt) -> Halt {
        match halt {
            Halt::Failed(why) => Halt::Failed(if self.server_is_ours().is_ok() { why } else { CHANGED.into() }),
            cancelled => cancelled,
        }
    }

    /// Wait until the server is ready. `cancel` is `None` while going back.
    async fn ready(&self, mut cancel: Option<&mut watch::Receiver<bool>>) -> Result<Status, Halt> {
        loop {
            self.server_is_ours()?;
            let status = self.measurer.host.status().await;
            match status.state {
                Phase::Ready => return Ok(status),
                Phase::Starting => {}
                _ => {
                    let why = status.reason.unwrap_or_else(|| "The server did not get ready.".into());
                    return Err(Halt::Failed(why));
                }
            }
            match cancel.as_deref_mut() {
                Some(cancel) => tokio::select! {
                    _ = tokio::time::sleep(POLL) => {}
                    _ = cancelled(cancel) => return Err(Halt::Cancelled),
                },
                None => tokio::time::sleep(POLL).await,
            }
        }
    }

    /// Stop the server and start it with `req`, if nobody else acted.
    async fn swap(&self, req: StartRequest) -> Result<Result<(), String>, Halt> {
        let data_dir = self.state.config.data_dir.clone();
        let actor = self.plan.actor.clone();
        let swapped =
            engine_host::swap(self.host(), self.state.db.clone(), data_dir, actor, &self.progress.count, req).await;
        match swapped {
            Swapped::Done => Ok(Ok(())),
            Swapped::Refused(why) => Ok(Err(why)),
            Swapped::Changed => {
                self.progress.left_alone.store(true, SeqCst);
                Err(Halt::Failed(CHANGED.into()))
            }
        }
    }

    async fn target(&self, status: &Status) -> Result<Target, Halt> {
        let (Some(run), Some(base_url)) = (&status.run, &status.endpoint) else {
            let why = status.reason.clone().unwrap_or_else(|| NOT_READY.into());
            return Err(self.told(Halt::Failed(why)));
        };
        let settings = &run.settings;
        let per_slot = status.metrics.context_per_slot.or_else(|| {
            settings.context.map(|c| u64::from(c) / u64::from(settings.parallel.unwrap_or(1).max(1)))
        });
        let slots = status.metrics.slots;
        Ok(Target { base_url: base_url.clone(), model: run.model_name.clone(), per_slot, slots })
    }

    /// One warm-up, then the rounds. A round something else disturbed is
    /// repeated once.
    async fn measure(&self, side: &str, target: &Target, cancel: &mut watch::Receiver<bool>) -> Result<Figures, Halt> {
        // Room for the reply and a short prompt.
        if target.per_slot.is_some_and(|n| n < u64::from(calls::OUTPUT_TOKENS) + calls::MARGIN_TOKENS) {
            return Err(Halt::Failed(TOO_SMALL.into()));
        }
        let expected = [target.per_slot, self.plan.new_per_slot].into_iter().flatten().min();
        let long = calls::long_chars(expected);
        self.step(format!("Measuring {side}: warm-up"));
        self.server_is_ours()?;
        let tag = format!("{}-{side}w", &self.plan.id[..8]);
        self.send(target, &tag, calls::SHORT_PROMPT.into(), 1, cancel).await?;

        let mut rounds: Vec<Round> = Vec::new();
        let mut disturbed = false;
        let mut could_tell = true;
        for number in 1..=ROUNDS {
            let mut kept = None;
            for attempt in 0..2 {
                self.step(format!(
                    "Measuring {side}: round {number} of {ROUNDS}{}",
                    if attempt > 0 { ", once more" } else { "" }
                ));
                let tag = format!("{}-{side}{number}{attempt}", &self.plan.id[..8]);
                let (round, busy, told) = self.round(target, &tag, long, cancel).await?;
                could_tell &= told;
                kept = Some((round, busy));
                if !busy {
                    break;
                }
            }
            if let Some((round, busy)) = kept {
                disturbed |= busy;
                rounds.push(round);
            }
        }
        let counted = rounds.iter().find_map(|r| r.long.as_ref()?.prompt_tokens);
        let estimated = long.filter(|_| counted.is_none()).map(|chars| (chars / 4) as i64);
        let together = match self.plan.together {
            true => Some(self.together(side, target, cancel).await?),
            false => None,
        };
        Ok(Figures {
            together,
            rows: report::rows(&rounds),
            long_chars: long.unwrap_or(0),
            long_tokens: counted.or(estimated),
            long_tokens_estimated: estimated.is_some(),
            shortened: long.is_some_and(|c| c < calls::FULL_LONG_CHARS),
            long_skipped: long.is_none().then(|| TOO_SMALL.to_string()),
            disturbed,
            could_tell,
        })
    }

    /// One call of this measurement, one of `alongside` sent together.
    async fn send(
        &self,
        target: &Target,
        tag: &str,
        prompt: String,
        alongside: u32,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<calls::Reply, Halt> {
        let client = self.client.as_ref();
        calls::call(&self.state, target, tag, prompt, alongside, client, cancel).await.map_err(|h| self.told(h))
    }

    /// Every level the server has slots for.
    async fn together(&self, side: &str, target: &Target, cancel: &mut watch::Receiver<bool>) -> Result<Together, Halt> {
        let slots = target.slots;
        let not_run = match slots {
            None => Some(NO_SLOTS),
            Some(n) if n < 2 => Some(ONE_SLOT),
            Some(_) => None,
        };
        let mut levels = Vec::new();
        if not_run.is_none() {
            for level in LEVELS.into_iter().filter(|n| slots.is_some_and(|s| u64::from(*n) <= s)) {
                levels.push(self.level(side, target, level, cancel).await?);
            }
        }
        Ok(Together { slots, not_run: not_run.map(String::from), levels })
    }

    /// The rounds of one level. A failed call ends the level, not the
    /// measurement. A disturbed round is repeated once.
    async fn level(
        &self,
        side: &str,
        target: &Target,
        level: u32,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Level, Halt> {
        let mut samples = Vec::new();
        let (mut overlapped, mut disturbed, mut could_tell) = (true, false, true);
        for number in 1..=ROUNDS {
            let mut kept = None;
            for attempt in 0..2 {
                self.step(format!(
                    "Measuring {side}: {level} at once, round {number} of {ROUNDS}{}",
                    if attempt > 0 { ", once more" } else { "" }
                ));
                let tag = format!("{}-{side}-l{level}-r{number}{attempt}", &self.plan.id[..8]);
                let batch = match self.batch(target, &tag, level, cancel).await {
                    Ok(batch) => batch,
                    Err(Halt::Cancelled) => return Err(Halt::Cancelled),
                    Err(Halt::Failed(why)) => {
                        // Someone else's stop is not the level's failure.
                        self.server_is_ours()?;
                        return Ok(Level { level, failed: Some(why), ..Default::default() });
                    }
                };
                could_tell &= batch.told;
                let busy = batch.busy;
                kept = Some(batch);
                if !busy {
                    break;
                }
            }
            if let Some(batch) = kept {
                disturbed |= batch.busy;
                overlapped &= batch.overlapped;
                samples.extend(batch.samples);
            }
        }
        Ok(Level { overlapped, disturbed, could_tell, ..report::level(level, &samples) })
    }

    /// `level` calls begun together.
    async fn batch(
        &self,
        target: &Target,
        tag: &str,
        level: u32,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<Batch, Halt> {
        let model = &target.model;
        let began = Utc::now();
        let open = calls::ledger(&self.state.db, model, self.measurer.since, began, &[]);
        let own = ask::asked(&self.measurer.host);
        self.server_is_ours()?;
        let calls: Vec<_> = (0..level)
            .map(|i| {
                let mut cancel = cancel.clone();
                let tag = format!("{tag}-c{i}");
                async move { self.send(target, &tag, calls::TOGETHER_PROMPT.into(), level, &mut cancel).await }
            })
            .collect();
        let replies = futures_util::future::try_join_all(calls).await?;
        let runs: Vec<String> = replies.iter().map(|r| r.run.clone()).collect();
        let after = calls::ledger(&self.state.db, model, self.measurer.since, began, &runs);
        let mut busy = open.is_some_and(|(open, _)| open > 0) || after.is_some_and(|(_, begun)| begun > 0);
        // A check of the model asks the server without the ledger.
        busy |= ask::asked_since(&self.measurer.host, own);
        busy |= replies.iter().any(|r| r.busy);
        let load_told = replies.iter().all(|r| r.could_tell);
        // The server's count where it gives one, the call times where not.
        let overlapped = level == 1
            || if load_told {
                replies.iter().any(|r| r.working >= u64::from(level))
            } else {
                replies.iter().map(|r| r.started).max() < replies.iter().map(|r| r.ended).min()
            };
        Ok(Batch {
            busy,
            told: load_told && open.is_some() && after.is_some(),
            overlapped,
            samples: replies.into_iter().map(|r| r.sample).collect(),
        })
    }

    /// The round, whether something else used the server, and whether that
    /// could be told.
    async fn round(
        &self,
        target: &Target,
        tag: &str,
        long: Option<usize>,
        cancel: &mut watch::Receiver<bool>,
    ) -> Result<(Round, bool, bool), Halt> {
        let model = &target.model;
        let began = Utc::now();
        let gateway = self.measurer.since;
        let open = |busy: &mut bool, told: &mut bool| match calls::ledger(&self.state.db, model, gateway, began, &[]) {
            Some((open, _)) => *busy |= open > 0,
            None => *told = false,
        };
        let (mut busy, mut told, mut sent) = (false, true, 0);
        let own = ask::asked(&self.measurer.host);
        // The short prompt has a tag of its own; the long one is sent twice.
        let mut prompts = vec![(format!("{tag}s"), calls::SHORT_PROMPT.to_string())];
        if let Some(chars) = long {
            let prompt = calls::long_prompt(chars);
            prompts.push((tag.to_string(), prompt.clone()));
            prompts.push((tag.to_string(), prompt));
        }
        let mut samples = Vec::new();
        for (tag, prompt) in prompts {
            self.server_is_ours()?;
            open(&mut busy, &mut told);
            let reply = self.send(target, &tag, prompt, 1, cancel).await?;
            sent += 1;
            busy |= reply.busy;
            told &= reply.could_tell;
            samples.push(reply.sample);
        }
        // More calls than this round made: a chat or another call of TOOL's.
        match calls::ledger(&self.state.db, model, self.measurer.since, began, &[]) {
            Some((_, begun)) => busy |= begun > sent,
            None => told = false,
        }
        // A check of the model asks the server without the ledger.
        busy |= ask::asked_since(&self.measurer.host, own);
        let mut samples = samples.into_iter();
        let round = Round { short: samples.next().unwrap_or_default(), long: samples.next(), again: samples.next() };
        Ok((round, busy, told))
    }

    /// Start with the new choices and measure them.
    async fn second(&self, req: StartRequest, mut cancel: watch::Receiver<bool>) -> Result<Figures, Halt> {
        if *cancel.borrow() {
            return Err(Halt::Cancelled);
        }
        self.step("Restarting the server with the changed setting");
        self.progress.swapped.store(true, SeqCst);
        if let Err(why) = self.swap(req).await? {
            // The count moves with a stop: refused before one, the old server
            // still runs and there is nothing to go back from.
            if self.progress.count.load(SeqCst) == self.plan.count {
                self.progress.swapped.store(false, SeqCst);
                return Err(self.told(Halt::Failed(format!("The comparison was not made and nothing was stopped: {why}"))));
            }
            // Told as someone else's act if that is what refused it.
            return Err(self.told(Halt::Failed(format!("The server did not start with the changed setting: {why}"))));
        }
        self.step("Loading the model with the changed setting");
        let status = self.ready(Some(&mut cancel)).await.map_err(|halt| match halt {
            // Not the setting's fault when someone else acted.
            Halt::Failed(why) if self.server_is_ours().is_ok() => {
                Halt::Failed(format!("The server did not start with the changed setting: {why}"))
            }
            other => other,
        })?;
        let target = self.target(&status).await?;
        self.measure("B", &target, &mut cancel).await
    }

    /// Back to the old choices: whether nothing went wrong on the way, and the
    /// sentence that says how it went. Someone else's act is not a failure.
    async fn restore(&self) -> (bool, String) {
        if self.progress.left_alone.load(SeqCst) {
            return (true, LEFT_ALONE.into());
        }
        self.step("Going back to your old settings");
        let before = self.progress.count.load(SeqCst);
        let gone_back = match self.swap(self.plan.old.clone()).await {
            Ok(Ok(())) => self.ready(None).await.map(|_| ()),
            Ok(Err(why)) => Err(Halt::Failed(why)),
            Err(halt) => Err(halt),
        };
        match gone_back {
            Ok(()) => (true, RESTORED.into()),
            // Stopped or started by someone else meanwhile.
            Err(_) if self.progress.left_alone.load(SeqCst) || self.server_is_ours().is_err() => {
                (true, LEFT_ALONE.into())
            }
            Err(halt) => {
                let why = match halt {
                    Halt::Failed(why) => why,
                    Halt::Cancelled => "It was cancelled.".into(),
                };
                let mut note = not_back(&why);
                // Refused before a stop, so B's server is the one still there.
                if self.progress.count.load(SeqCst) == before && engine_host::running(self.host()).is_some() {
                    note.push_str(" It still runs with the changed setting.");
                }
                (false, note)
            }
        }
    }
}

/// What one round of a level gave.
struct Batch {
    samples: Vec<Sample>,
    busy: bool,
    told: bool,
    overlapped: bool,
}

/// What came of the measurement, as it is stored.
struct Outcome {
    state: &'static str,
    note: Option<String>,
    a: Option<Figures>,
    b: Option<Figures>,
}

fn not_back(why: &str) -> String {
    format!("TOOL could not go back to your old settings: {why} The server is left as it is.")
}

fn of(halt: Halt) -> Outcome {
    let (state, note) = match halt {
        Halt::Cancelled => ("cancelled", None),
        Halt::Failed(why) => ("failed", Some(why)),
    };
    Outcome { state, note, a: None, b: None }
}

async fn work(ctx: Arc<Ctx>, mut cancel: watch::Receiver<bool>) -> Outcome {
    let a = async {
        let status = ctx.measurer.host.status().await;
        ctx.server_is_ours()?;
        let target = ctx.target(&status).await?;
        ctx.measure("A", &target, &mut cancel).await
    };
    let a = match a.await {
        Ok(a) => a,
        Err(halt) => return of(halt),
    };
    let Some(new) = ctx.plan.new.clone() else {
        return Outcome { state: "done", note: None, a: Some(a), b: None };
    };
    // A task of its own, so that going back happens even if it ends early.
    let second = {
        let (ctx, cancel) = (ctx.clone(), cancel.clone());
        tokio::spawn(async move { ctx.second(new, cancel).await })
    };
    let b = second.await.unwrap_or_else(|_| Err(Halt::Failed("The measurement ended unexpectedly.".into())));
    let (went_back, how) = if ctx.progress.swapped.load(SeqCst) {
        // Its own task too: however going back ends, something is said.
        let ctx = ctx.clone();
        tokio::spawn(async move { ctx.restore().await })
            .await
            .unwrap_or_else(|_| (false, not_back("It ended unexpectedly.")))
    } else {
        (true, String::new())
    };
    // A's figures are finished, so they stay however B ended.
    let mut outcome = match b {
        Ok(b) => Outcome { state: "done", note: None, a: Some(a), b: Some(b) },
        Err(halt) => Outcome { a: Some(a), ..of(halt) },
    };
    if !went_back {
        outcome.state = "not_restored";
    }
    let note = [outcome.note.take().unwrap_or_default(), how];
    outcome.note = Some(note.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ")).filter(|s| !s.is_empty());
    outcome
}

pub(super) async fn run(measurer: Measurer, state: AppState, plan: Plan, cancel: watch::Receiver<bool>) {
    let progress = Progress {
        count: AtomicU64::new(plan.count),
        swapped: AtomicBool::new(false),
        left_alone: AtomicBool::new(false),
    };
    let id = plan.id.clone();
    let db = state.db.clone();
    let ctx = Arc::new(Ctx { measurer, state, plan, progress, client: calls::metrics_client() });
    let outcome = work(ctx, cancel).await;
    let stored = store::finish(&db, &id, outcome.state, outcome.note.as_deref(), outcome.a.as_ref(), outcome.b.as_ref());
    if let Err(e) = stored {
        tracing::warn!(error = %e, "could not store a measurement");
    }
}
