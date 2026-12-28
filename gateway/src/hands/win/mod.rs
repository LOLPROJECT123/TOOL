//! The watch on Windows: a thread of its own with a hook for the keyboard, one
//! for the mouse and the stop key. It keeps the numbers and marks of the
//! watch's memory; of a record it reads single fields and nothing else.
//! `machine.rs` starts it for a session.

mod hooks;
mod machine;
mod sign;
mod thread;

pub(super) use machine::Windows;

// This module is in a test build only when the CI feature is on.
#[cfg(test)]
mod ci_tests;

use super::shown::{self, News};
use super::{events, Halt, StopKey, Watch};
use crate::hands::desk::Sign;
use crate::hands::host::Arming;
use crate::hands::session::SharedClock;
use crate::hands::types::{Refusal, SignView};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicU8, Ordering::SeqCst};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use uuid::Uuid;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{UnhookWindowsHookEx, HHOOK};

/// The thread beats every 100 ms; this long without one, it counts as dead.
const BEAT_STALE: Duration = Duration::from_millis(300);
const START_WAITS: Duration = Duration::from_secs(2);
const END_WAITS: Duration = Duration::from_secs(1);
/// No owner input has been seen.
const NEVER: u64 = u64::MAX;

/// Held down, these mean the owner's hands are not off.
const HELD: [VIRTUAL_KEY; 10] = [
    VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN, VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2,
];

/// What the watch's thread tells the gateway's side: numbers and marks only.
struct Shared {
    since: Instant,
    beat_ms: AtomicU64,
    /// When the session last ticked, or the watch was ready.
    ticked_ms: AtomicU64,
    owner_ms: AtomicU64,
    owner_input: AtomicBool,
    /// 0, or the first mark that ends a session.
    halt: AtomicU8,
    dead: AtomicBool,
    stop_key: AtomicU8,
    /// How often the owner's mark was cleared; the memory follows.
    cleared: AtomicU32,
    /// The thread is asked to leave; it looks at each message and beat.
    leave: AtomicBool,
    keyboard: AtomicIsize,
    mouse: AtomicIsize,
    /// What the sign is to show. Never taken in a hook.
    wanted: Mutex<Wanted>,
    /// The number of the last text painted.
    painted: AtomicU64,
    sign_up: AtomicBool,
    /// The sign's window, while there is one.
    window: AtomicIsize,
    /// For the screen tests: key-downs the hook saw, how many it had seen when
    /// the last answer key arrived, and where the last button went down.
    #[cfg(test)]
    keys_seen: AtomicU32,
    #[cfg(test)]
    keys_at_answer: AtomicU32,
    #[cfg(test)]
    down_at: AtomicU64,
}

/// The text for the sign, and a number that changes with it.
#[derive(Default)]
struct Wanted {
    number: u64,
    view: Option<SignView>,
}

impl Shared {
    fn new() -> Self {
        Shared {
            since: Instant::now(),
            beat_ms: AtomicU64::new(0),
            ticked_ms: AtomicU64::new(0),
            owner_ms: AtomicU64::new(NEVER),
            owner_input: AtomicBool::new(false),
            halt: AtomicU8::new(0),
            dead: AtomicBool::new(false),
            stop_key: AtomicU8::new(0),
            cleared: AtomicU32::new(0),
            leave: AtomicBool::new(false),
            keyboard: AtomicIsize::new(0),
            mouse: AtomicIsize::new(0),
            wanted: Mutex::default(),
            painted: AtomicU64::new(0),
            sign_up: AtomicBool::new(false),
            window: AtomicIsize::new(0),
            #[cfg(test)]
            keys_seen: AtomicU32::new(0),
            #[cfg(test)]
            keys_at_answer: AtomicU32::new(0),
            #[cfg(test)]
            down_at: AtomicU64::new(0),
        }
    }

    fn wanted(&self) -> MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.since.elapsed().as_millis()).unwrap_or(NEVER)
    }

    fn beat(&self) {
        self.beat_ms.store(self.now_ms(), SeqCst);
    }

    fn ticked(&self) {
        self.ticked_ms.store(self.now_ms(), SeqCst);
    }

    /// Since the last tick.
    fn since_tick_ms(&self) -> u64 {
        self.now_ms().saturating_sub(self.ticked_ms.load(SeqCst))
    }

    fn owner_seen(&self) {
        self.owner_input.store(true, SeqCst);
        self.owner_ms.store(self.now_ms(), SeqCst);
    }

    /// The mark that ends a session: the first one, but for what `holds` says.
    fn ends(&self, new: Halt) {
        if new == Halt::OwnerInput {
            return;
        }
        let mut held = self.halt.load(SeqCst);
        loop {
            let next = code(shown::holds(marked(held), new));
            match self.halt.compare_exchange(held, next, SeqCst, SeqCst) {
                Ok(_) => break,
                Err(now) => held = now,
            }
        }
    }

    /// Since the last beat.
    fn quiet_beat_ms(&self) -> u64 {
        self.now_ms().saturating_sub(self.beat_ms.load(SeqCst))
    }

    fn died(&self) {
        self.dead.store(true, SeqCst);
    }

    /// Asks the thread to leave. A mark, not a message: a thread that has left
    /// on its own has no number that is still its own.
    fn stop(&self) {
        self.leave.store(true, SeqCst);
    }

    /// Whether the thread is to stop serving.
    fn over(&self) -> bool {
        self.leave.load(SeqCst) || self.dead.load(SeqCst)
    }

    /// Gives the watch up from outside its thread: dead first, so a thread
    /// that is only slow does not go on serving, then the hooks come off.
    fn give_up(&self) {
        self.died();
        self.stop();
        self.unhook();
    }

    /// Takes the hooks off, from the thread as it leaves, or from outside so
    /// that a thread that hangs does not slow the owner's typing.
    fn unhook(&self) {
        for hook in [&self.keyboard, &self.mouse] {
            let hook = hook.swap(0, SeqCst);
            if hook != 0 {
                // SAFETY: a hook handle; one already removed only gives an error.
                if unsafe { UnhookWindowsHookEx(HHOOK(hook)) }.is_err() {
                    tracing::warn!("computer control: a hook was not there to remove");
                }
            }
        }
    }
}

fn code(halt: Halt) -> u8 {
    match halt {
        Halt::OwnerInput => 0,
        Halt::StopKey => 1,
        Halt::Locked => 2,
        Halt::Slept => 3,
        Halt::Switched => 4,
        Halt::KeysTaken => 5,
        Halt::NotTicked => 6,
    }
}

/// The ending mark a code stands for.
fn marked(code: u8) -> Option<Halt> {
    match code {
        1 => Some(Halt::StopKey),
        2 => Some(Halt::Locked),
        3 => Some(Halt::Slept),
        4 => Some(Halt::Switched),
        5 => Some(Halt::KeysTaken),
        6 => Some(Halt::NotTicked),
        _ => None,
    }
}

/// The running watch. Dropping it ends its thread.
struct WinWatch {
    shared: Arc<Shared>,
    done: Receiver<()>,
    news: Receiver<News>,
}

/// The sign on the screen, painted by the watch's thread.
struct WinSign(Arc<Shared>);

impl Sign for WinSign {
    /// Never waits: the caller may hold the session's lock.
    fn show(&self, view: &SignView) -> bool {
        let number = {
            let mut wanted = self.0.wanted();
            if wanted.view.as_ref() != Some(view) {
                wanted.number += 1;
                wanted.view = Some(view.clone());
            }
            wanted.number
        };
        self.0.painted.load(SeqCst) == number && self.up()
    }

    fn hide(&self) {
        let mut wanted = self.0.wanted();
        if wanted.view.take().is_some() {
            wanted.number += 1;
        }
    }

    fn up(&self) -> bool {
        self.0.sign_up.load(SeqCst) && self.0.wanted().view.is_some() && !self.0.dead.load(SeqCst)
    }
}

impl WinWatch {
    /// `clock` is the session's own, which dates the proofs. Private: the two
    /// makers below are the ways in.
    fn start(clock: SharedClock) -> Result<Self, Refusal> {
        let shared = Arc::new(Shared::new());
        let tag = events::session_tag(Uuid::new_v4().as_u128() as u64);
        let (ready, is_ready) = sync_channel(1);
        let (finished, done) = sync_channel(1);
        // Answers beyond these are dropped: the owner answers again.
        let (tell, news) = sync_channel(8);
        let theirs = shared.clone();
        std::thread::Builder::new()
            .name("hands-watch".into())
            .spawn(move || {
                thread::run(clock, tag, theirs, tell, ready);
                // Nobody may be waiting any more.
                let _ = finished.send(());
            })
            .map_err(|_| Refusal::NotSeen)?;
        match is_ready.recv_timeout(START_WAITS) {
            Ok(Ok(())) => Ok(WinWatch { shared, done, news }),
            Ok(Err(refusal)) => Err(refusal),
            Err(_) => {
                shared.give_up();
                Err(Refusal::NotSeen)
            }
        }
    }

    fn sign(&self) -> WinSign {
        WinSign(self.shared.clone())
    }

    /// The next thing the sign's window has to tell, if any.
    fn news(&self) -> Option<News> {
        self.news.try_recv().ok()
    }

    /// The maker of the screen tests, which run on CI's runner only.
    #[cfg(test)]
    fn for_ci(_: &ci_tests::CiRunner, clock: SharedClock) -> Result<Self, Refusal> {
        Self::start(clock)
    }

    /// The watch of a session: only what holds the sessions can make an
    /// `Arming`.
    fn for_owner(_: Arming, clock: SharedClock) -> Result<Self, Refusal> {
        Self::start(clock)
    }
}

impl Drop for WinWatch {
    fn drop(&mut self) {
        self.shared.stop();
        if self.done.recv_timeout(END_WAITS).is_err() {
            self.shared.give_up();
        }
    }
}

impl Watch for WinWatch {
    fn halted(&self) -> Option<Halt> {
        // Just woken, the thread may not have beaten yet.
        if !self.shared.dead.load(SeqCst) && shown::slept(self.shared.quiet_beat_ms()) {
            self.shared.ends(Halt::Slept);
        }
        let ending = marked(self.shared.halt.load(SeqCst));
        ending.or_else(|| self.shared.owner_input.load(SeqCst).then_some(Halt::OwnerInput))
    }

    fn clear_halt(&self) {
        // The mark first: input seen once the memory is cleared sets it again.
        self.shared.owner_input.store(false, SeqCst);
        self.shared.cleared.fetch_add(1, SeqCst);
    }

    fn alive(&self) -> bool {
        let quiet = self.shared.quiet_beat_ms();
        if u128::from(quiet) >= BEAT_STALE.as_millis() && !self.shared.dead.swap(true, SeqCst) {
            self.shared.unhook();
        }
        !self.shared.dead.load(SeqCst)
    }

    fn quiet_for(&self) -> Duration {
        match self.shared.owner_ms.load(SeqCst) {
            NEVER => Duration::MAX,
            seen => Duration::from_millis(self.shared.now_ms().saturating_sub(seen)),
        }
    }

    fn hands_off(&self) -> bool {
        // SAFETY: reads whether one key or button is down now.
        HELD.iter().all(|key| unsafe { GetAsyncKeyState(i32::from(key.0)) } >= 0)
    }

    fn stop_key(&self) -> Option<StopKey> {
        match self.shared.stop_key.load(SeqCst) {
            1 => Some(StopKey::CtrlAltEsc),
            2 => Some(StopKey::CtrlAltF12),
            _ => None,
        }
    }

    fn ticked(&self) {
        self.shared.ticked();
    }
}
