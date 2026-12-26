//! The watch on Windows: a thread of its own with a hook for the keyboard, one
//! for the mouse and the stop key. It keeps the numbers and marks of the
//! watch's memory; of a record it reads single fields and nothing else.
//! Nothing starts it yet.

mod hooks;
mod thread;

// This module is in a test build only when the CI feature is on.
#[cfg(test)]
mod ci_tests;

use super::{events, Halt, StopKey, Watch};
use crate::hands::session::SharedClock;
use crate::hands::types::Refusal;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, AtomicU8, Ordering::SeqCst};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::Arc;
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
}

impl Shared {
    fn new() -> Self {
        Shared {
            since: Instant::now(),
            beat_ms: AtomicU64::new(0),
            owner_ms: AtomicU64::new(NEVER),
            owner_input: AtomicBool::new(false),
            halt: AtomicU8::new(0),
            dead: AtomicBool::new(false),
            stop_key: AtomicU8::new(0),
            cleared: AtomicU32::new(0),
            leave: AtomicBool::new(false),
            keyboard: AtomicIsize::new(0),
            mouse: AtomicIsize::new(0),
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.since.elapsed().as_millis()).unwrap_or(NEVER)
    }

    fn beat(&self) {
        self.beat_ms.store(self.now_ms(), SeqCst);
    }

    fn owner_seen(&self) {
        self.owner_input.store(true, SeqCst);
        self.owner_ms.store(self.now_ms(), SeqCst);
    }

    /// The first mark that ends a session stays.
    fn ends(&self, halt: Halt) {
        let code = match halt {
            Halt::OwnerInput => return,
            Halt::StopKey => 1,
            Halt::Locked => 2,
            Halt::Slept => 3,
            Halt::Switched => 4,
        };
        let _ = self.halt.compare_exchange(0, code, SeqCst, SeqCst);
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

/// The running watch. Dropping it ends its thread.
struct WinWatch {
    shared: Arc<Shared>,
    done: Receiver<()>,
}

impl WinWatch {
    /// `clock` is the session's own, which dates the proofs. Private: a maker
    /// for a session the owner starts comes with the session's wiring.
    fn start(clock: SharedClock) -> Result<Self, Refusal> {
        let shared = Arc::new(Shared::new());
        let tag = events::session_tag(Uuid::new_v4().as_u128() as u64);
        let (ready, is_ready) = sync_channel(1);
        let (finished, done) = sync_channel(1);
        let theirs = shared.clone();
        std::thread::Builder::new()
            .name("hands-watch".into())
            .spawn(move || {
                thread::run(clock, tag, theirs, ready);
                // Nobody may be waiting any more.
                let _ = finished.send(());
            })
            .map_err(|_| Refusal::NotSeen)?;
        match is_ready.recv_timeout(START_WAITS) {
            Ok(Ok(())) => Ok(WinWatch { shared, done }),
            Ok(Err(refusal)) => Err(refusal),
            Err(_) => {
                shared.give_up();
                Err(Refusal::NotSeen)
            }
        }
    }

    /// The maker of the screen tests, which run on CI's runner only.
    #[cfg(test)]
    fn for_ci(_: &ci_tests::CiRunner, clock: SharedClock) -> Result<Self, Refusal> {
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
        match self.shared.halt.load(SeqCst) {
            1 => Some(Halt::StopKey),
            2 => Some(Halt::Locked),
            3 => Some(Halt::Slept),
            4 => Some(Halt::Switched),
            _ => self.shared.owner_input.load(SeqCst).then_some(Halt::OwnerInput),
        }
    }

    fn clear_halt(&self) {
        // The mark first: input seen once the memory is cleared sets it again.
        self.shared.owner_input.store(false, SeqCst);
        self.shared.cleared.fetch_add(1, SeqCst);
    }

    fn alive(&self) -> bool {
        let quiet = self.shared.now_ms().saturating_sub(self.shared.beat_ms.load(SeqCst));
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
}
