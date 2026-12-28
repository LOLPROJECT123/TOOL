//! The one control session of the running program and the thread that runs it.
//! Nothing here reads a screen or sends input, and no route starts a session
//! yet. What a session can do so far is start, show its sign and end.

use super::desk::{Clock, Desk, Outcome, Record, Sign, StepRecord};
use super::gate::Cleared;
use super::session::{Session, SharedClock};
use super::state::*;
use super::types::*;
use super::watch::{News, Watch};
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

/// Between two ticks.
const BEAT: Duration = Duration::from_millis(100);
/// How long a start waits for the sign to be painted, and how often it asks.
const PAINT_WAITS: Duration = Duration::from_secs(1);
const PAINT_ASKS: Duration = Duration::from_millis(20);
/// How long a start waits for the thread of the session before it.
const OLD_DRIVE_WAITS: Duration = Duration::from_secs(1);
/// How long the end of the program waits for this.
const SHUTDOWN_WAITS: Duration = Duration::from_secs(2);
/// News taken in at one tick; the rest waits for the next.
const NEWS_AT_ONCE: usize = 8;
/// How long reading the state waits for the session.
const READ_WAITS: Duration = Duration::from_millis(500);

/// What this computer is called where computer control is not built for it.
const THIS: &str = if cfg!(target_os = "macos") {
    "Mac"
} else if cfg!(target_os = "linux") {
    "Linux computer"
} else {
    "computer"
};

/// Only this file can make one: a real watch is started for a session held
/// here and for nothing else.
pub(in crate::hands) struct Arming(());

/// Takes the watch's hooks off from outside the thread that has the parts.
pub(in crate::hands) type Cut = Box<dyn Fn() + Send>;

/// What a session needs of one computer.
pub(in crate::hands) trait Machine: Send + Sync {
    /// Looks at what rules this computer out, claims it and starts the watch.
    fn start(&self, arming: Arming, clock: SharedClock) -> Result<Box<dyn Parts>, Refusal>;
}

/// What runs while a session does. One thread makes it, uses it and ends it.
pub(in crate::hands) trait Parts {
    fn watch(&self) -> &dyn Watch;
    fn sign(&self) -> &dyn Sign;
    /// The next thing the sign has to tell, if any.
    fn news(&self) -> Option<News>;
    fn cut(&self) -> Cut;
    /// Ends the watch and gives the claim back; `false` if its thread did not
    /// leave.
    fn close(self: Box<Self>) -> bool;
}

/// What rules a computer out before anything is started. `elevated` is `None`
/// if it could not be read, which counts as yes.
pub(in crate::hands) fn ruled_out(elevated: Option<bool>, remote: bool) -> Option<Refusal> {
    if elevated != Some(false) {
        Some(Refusal::Administrator)
    } else {
        remote.then_some(Refusal::RemoteSession)
    }
}

/// The thread of one session.
struct Drive {
    /// Nothing is sent: it closes when the thread has ended its parts.
    done: Receiver<()>,
    cut: Arc<Mutex<Option<Cut>>>,
}

pub(in crate::hands) struct Hands {
    machine: Arc<dyn Machine>,
    clock: SharedClock,
    session: Arc<Mutex<Session>>,
    /// The one place for a drive.
    drive: Mutex<Option<Drive>>,
    /// A watch did not stop. Nothing starts again until the program does.
    stuck: Arc<AtomicBool>,
    /// The program is ending.
    closing: Arc<AtomicBool>,
}

/// The running program's one. A test build has no real machine in it.
static HANDS: LazyLock<Hands> = LazyLock::new(|| Hands::new(this_machine()));

/// Ends the session and waits for its thread, never without a limit.
pub(in crate::hands) fn shutdown() {
    HANDS.shutdown();
}

fn this_machine() -> Box<dyn Machine> {
    #[cfg(all(windows, not(test)))]
    {
        super::watch::windows_machine()
    }
    #[cfg(any(not(windows), test))]
    {
        Box::new(NoMachine)
    }
}

impl Hands {
    pub(in crate::hands) fn new(machine: Box<dyn Machine>) -> Self {
        Self::with_clock(machine, Arc::new(Monotonic))
    }

    /// The clock is the session's: it dates the ticks and the proofs.
    fn with_clock(machine: Box<dyn Machine>, clock: SharedClock) -> Self {
        Hands {
            machine: Arc::from(machine),
            session: Arc::new(Mutex::new(Session::new(clock.clone(), Arc::new(NoRecord)))),
            clock,
            drive: Mutex::default(),
            stuck: Arc::default(),
            closing: Arc::default(),
        }
    }

    /// A session with no program, to try the sign and the stop: on success it
    /// waits for the owner's start. Blocks while the watch starts.
    pub(in crate::hands) fn try_the_stop(&self, minutes: u32) -> Result<(), Refusal> {
        let time = Duration::from_secs(u64::from(minutes) * 60);
        let started = self.begin(Limits { time, ..Limits::default() })?;
        // The thread says how the start went, or is gone.
        started.recv().unwrap_or(Err(Refusal::FellBehind))
    }

    /// Takes the one place for a drive and starts its thread.
    fn begin(&self, limits: Limits) -> Result<Receiver<Result<(), Refusal>>, Refusal> {
        let mut slot = by(&self.drive, Instant::now() + OLD_DRIVE_WAITS).ok_or(Refusal::AlreadyOn)?;
        if self.closing.load(SeqCst) {
            return Err(Refusal::Off);
        }
        if self.stuck.load(SeqCst) {
            return Err(Refusal::WatchStuck);
        }
        if slot.as_ref().is_some_and(|old| !gone(&old.done, OLD_DRIVE_WAITS)) {
            return Err(Refusal::AlreadyOn);
        }
        let (finished, done) = channel::<()>();
        let (tell, started) = sync_channel(1);
        let cut = Arc::new(Mutex::new(None));
        let run = Run {
            machine: self.machine.clone(),
            clock: self.clock.clone(),
            session: self.session.clone(),
            stuck: self.stuck.clone(),
            closing: self.closing.clone(),
            cut: cut.clone(),
        };
        std::thread::Builder::new()
            .name("hands-drive".into())
            .spawn(move || {
                // Closed last, when everything else of this thread is gone.
                let _finished = finished;
                run.drive(limits, tell);
            })
            .map_err(|_| Refusal::FellBehind)?;
        *slot = Some(Drive { done, cut });
        Ok(started)
    }

    /// What a page may be told: "off", "waiting" for the owner, "on" or
    /// "unknown", and the last reason. A session is held to its ticks here
    /// too, so a drive that hangs does not leave it "on" or "waiting". A watch
    /// that did not stop is the reason from then on.
    pub(in crate::hands) fn read(&self) -> (&'static str, Option<Refusal>) {
        let stuck = || self.stuck.load(SeqCst).then_some(Refusal::WatchStuck);
        let Some(mut session) = by(&self.session, Instant::now() + READ_WAITS) else {
            return ("unknown", stuck());
        };
        let limit = match session.state() {
            // The start waits for the paint with no tick.
            State::Armed { .. } => PAINT_WAITS + TICK_STALE,
            _ => TICK_STALE,
        };
        if !matches!(session.state(), State::Off) {
            // An end says why in the notice, which is read below.
            let _ = session.check_ticked_within(limit);
        }
        let state = match session.state() {
            State::Off => "off",
            State::On => "on",
            _ => "waiting",
        };
        (state, stuck().or_else(|| session.notice().cloned()))
    }

    pub(in crate::hands) fn shutdown(&self) {
        let deadline = Instant::now() + SHUTDOWN_WAITS;
        self.closing.store(true, SeqCst);
        if let Some(mut session) = by(&self.session, deadline) {
            session.end(None);
        }
        let Some(slot) = by(&self.drive, deadline) else { return self.stopped_answering(None) };
        let Some(drive) = slot.as_ref() else { return };
        if !gone(&drive.done, deadline.saturating_duration_since(Instant::now())) {
            self.stopped_answering(Some(drive));
        }
    }

    fn stopped_answering(&self, drive: Option<&Drive>) {
        self.stuck.store(true, SeqCst);
        if let Some(cut) = drive.and_then(|d| by(&d.cut, Instant::now())) {
            cut.iter().for_each(|cut| cut());
        }
        tracing::warn!("computer control: its thread did not end in time");
    }
}

/// What the drive thread has.
struct Run {
    machine: Arc<dyn Machine>,
    clock: SharedClock,
    session: Arc<Mutex<Session>>,
    stuck: Arc<AtomicBool>,
    closing: Arc<AtomicBool>,
    cut: Arc<Mutex<Option<Cut>>>,
}

impl Run {
    fn drive(self, limits: Limits, tell: SyncSender<Result<(), Refusal>>) {
        let parts = match self.machine.start(Arming(()), self.clock.clone()) {
            Ok(parts) => parts,
            Err(why) => {
                locked(&self.session).refused(why.clone());
                let _ = tell.send(Err(why));
                return;
            }
        };
        // Made after the parts, so a failing thread ends the session first and
        // then drops them.
        let _before_the_parts = EndIfFailed(self.session.clone());
        *self.cut.lock().unwrap_or_else(PoisonError::into_inner) = Some(parts.cut());
        let shown = self.show(&*parts, limits);
        if shown.is_ok() {
            let _ = tell.send(Ok(()));
            self.run(&*parts);
        }
        // The session is off from here on.
        if !parts.close() {
            self.stuck.store(true, SeqCst);
            tracing::warn!("computer control: the watch did not stop");
        }
        // The session kept the reason as it ended.
        if let Err(why) = shown {
            let _ = tell.send(Err(why));
        }
    }

    /// Arms the session and waits for its sign to be painted.
    fn show(&self, parts: &dyn Parts, limits: Limits) -> Result<(), Refusal> {
        let (watch, sign) = (parts.watch(), parts.sign());
        {
            let mut session = locked(&self.session);
            if self.closing.load(SeqCst) {
                return Err(Refusal::Off);
            }
            session.arm(Vec::new(), limits)?;
            session.draw(sign, watch);
        }
        // No tick until it is painted or the wait is over: a tick takes a sign
        // that is not up yet for one that is lost.
        let until = Instant::now() + PAINT_WAITS;
        loop {
            {
                let mut session = locked(&self.session);
                session.draw(sign, watch);
                let ended = matches!(session.state(), State::Off)
                    || watch.halted().is_some_and(|halt| halt.ending().is_some());
                if ended || session.on_screen() || Instant::now() >= until {
                    break;
                }
            }
            std::thread::sleep(PAINT_ASKS);
        }
        // Always a tick after the wait: it decides why a sign is not there, and
        // an answer read next finds a recent one.
        let mut session = locked(&self.session);
        session.tick(&NoDesk, watch, sign);
        if !session.on_screen() {
            session.end(Some(Refusal::NoSign));
            // A sign that is up and not painted is told to go.
            session.draw(sign, watch);
        }
        match session.state() {
            State::Off => Err(session.notice().cloned().unwrap_or(Refusal::Off)),
            _ => Ok(()),
        }
    }

    /// Until the session is off.
    fn run(&self, parts: &dyn Parts) {
        let (watch, sign) = (parts.watch(), parts.sign());
        loop {
            std::thread::sleep(BEAT);
            let mut session = locked(&self.session);
            // The end of the program may not have got the session in time.
            if self.closing.load(SeqCst) {
                session.end(None);
            }
            for news in std::iter::from_fn(|| parts.news()).take(NEWS_AT_ONCE) {
                match news {
                    News::Read(card) => session.card_read(card),
                    // An answer that is refused changes nothing the sign does
                    // not show.
                    News::Answer(answer) => drop(session.on_sign(answer, &NoDesk, watch, sign)),
                }
            }
            session.tick(&NoDesk, watch, sign);
            if matches!(session.state(), State::Off) {
                return;
            }
        }
    }
}

/// Ends the session if its thread fails.
struct EndIfFailed(Arc<Mutex<Session>>);

impl Drop for EndIfFailed {
    fn drop(&mut self) {
        if std::thread::panicking() {
            locked(&self.0).end(Some(Refusal::FellBehind));
        }
    }
}

/// The session. A thread that failed while it held it ends it.
fn locked(session: &Mutex<Session>) -> MutexGuard<'_, Session> {
    session.lock().unwrap_or_else(|failed| {
        session.clear_poison();
        let mut held = failed.into_inner();
        held.end(Some(Refusal::FellBehind));
        held
    })
}

/// The lock, or nothing if it is not free by `deadline`.
fn by<T>(lock: &Mutex<T>, deadline: Instant) -> Option<MutexGuard<'_, T>> {
    loop {
        match lock.try_lock() {
            Ok(held) => return Some(held),
            Err(TryLockError::Poisoned(failed)) => return Some(failed.into_inner()),
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => return None,
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}

/// Whether the thread is gone, waiting for it up to `wait`.
fn gone(done: &Receiver<()>, wait: Duration) -> bool {
    !matches!(done.recv_timeout(wait), Err(RecvTimeoutError::Timeout))
}

struct Monotonic;

impl Clock for Monotonic {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// There is no record yet, so nothing that needs one is done.
struct NoRecord;

impl Record for NoRecord {
    fn before(&self, _: &StepRecord) -> Result<(), ()> {
        Err(())
    }
    fn after(&self, _: uuid::Uuid, _: Outcome) -> Result<(), ()> {
        Err(())
    }
}

/// There is no desktop yet: nothing is seen on it and nothing is done.
struct NoDesk;

impl Desk for NoDesk {
    fn windows(&self) -> Vec<WindowRef> {
        Vec::new()
    }
    fn look(&self, _: &[AppRef]) -> Result<Look, DeskError> {
        Err(DeskError::NotSeen)
    }
    fn fresh(&self, _: &Element) -> Result<Element, DeskError> {
        Err(DeskError::Gone)
    }
    fn top_at(&self, _: Point) -> Option<u64> {
        None
    }
    fn front(&self) -> Option<u64> {
        None
    }
    fn focused(&self) -> Option<Element> {
        None
    }
    fn answering(&self, _: u64) -> bool {
        false
    }
    fn act(&self, _: Cleared) -> Result<Done, DeskError> {
        Err(DeskError::NotSeen)
    }
}

/// Where computer control is not built, and in a test build.
#[cfg(any(not(windows), test))]
struct NoMachine;

#[cfg(any(not(windows), test))]
impl Machine for NoMachine {
    fn start(&self, _: Arming, _: SharedClock) -> Result<Box<dyn Parts>, Refusal> {
        Err(Refusal::NotBuiltHere(THIS))
    }
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
