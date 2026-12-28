//! The watch over the owner's own input, and the proof of a real key or click.
//! The proof, the watch's memory and what makes the one from the other are
//! private to this module, so only it and the modules inside it can use them.
//! The watch on Windows is one of those.

use super::session::SharedClock;
use super::state::SignAnswer;
use super::types::{Rect, Refusal};
use std::time::{Duration, Instant};

#[path = "watch_state.rs"]
mod memory;

use memory::{Event, Memory};

#[path = "watch_events.rs"]
mod events;

#[path = "watch_sign.rs"]
mod shown;

pub(in crate::hands) use shown::News;

// Left out of test builds unless the screen tests of CI are asked for.
#[cfg(all(windows, any(not(test), feature = "hands-ci-screen-tests")))]
#[path = "win/mod.rs"]
mod win;

/// Computer control on Windows itself. A test build does not get it here.
#[cfg(all(windows, not(test)))]
pub(in crate::hands) fn windows_machine() -> Box<dyn super::host::Machine> {
    Box::new(win::Windows)
}

/// The key that ends a session, as it could be set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopKey {
    CtrlAltEsc,
    CtrlAltF12,
}

impl StopKey {
    pub fn name(self) -> &'static str {
        match self {
            StopKey::CtrlAltEsc => "Ctrl+Alt+Esc",
            StopKey::CtrlAltF12 => "Ctrl+Alt+F12",
        }
    }
}

/// The mark the watch left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    OwnerInput,
    StopKey,
    /// The screen was locked.
    Locked,
    /// The computer went to sleep.
    Slept,
    /// The desktop switched, a remote session connected or the user changed.
    Switched,
    /// Another program has a key that answers the sign.
    KeysTaken,
    /// No tick reached the watch for too long, and it gave up.
    NotTicked,
}

impl Halt {
    /// Why this ends the session, or `None` for the owner's input, which only
    /// holds it.
    pub fn ending(self) -> Option<Refusal> {
        match self {
            Halt::OwnerInput => None,
            Halt::StopKey => Some(Refusal::EndedByStopKey),
            Halt::Locked => Some(Refusal::EndedLocked),
            Halt::Slept => Some(Refusal::EndedSlept),
            Halt::Switched => Some(Refusal::EndedSwitched),
            Halt::KeysTaken => Some(Refusal::AnswerKeys),
            Halt::NotTicked => Some(Refusal::FellBehind),
        }
    }
}

pub trait Watch {
    /// The mark left. The first one that ends a session stays: neither another
    /// one nor the owner's input takes its place.
    fn halted(&self) -> Option<Halt>;
    /// Clears the mark left by the owner's input. A stop stays.
    fn clear_halt(&self);
    /// The watch answered lately.
    fn alive(&self) -> bool;
    /// How long the owner has not touched anything.
    fn quiet_for(&self) -> Duration;
    /// No modifier key and no mouse button is held down.
    fn hands_off(&self) -> bool;
    /// The stop key that works now, or `None` if none could be set up.
    fn stop_key(&self) -> Option<StopKey>;
    /// The session ticked. A watch not told of one for a while gives up by
    /// itself.
    fn ticked(&self);
}

/// The proof that one answer on the sign came from a real key or click. It
/// holds that answer and when the key or the button went down, and cannot be
/// copied.
#[derive(Debug)]
pub struct RealInput {
    answer: SignAnswer,
    at: Instant,
}

impl RealInput {
    fn new(answer: SignAnswer, at: Instant) -> Self {
        RealInput { answer, at }
    }

    pub(in crate::hands) fn answer(&self) -> SignAnswer {
        self.answer
    }

    pub(in crate::hands) fn at(&self) -> Instant {
        self.at
    }
}

/// An answer as it reaches the session.
#[derive(Debug)]
pub enum Answered {
    Real(RealInput),
    /// From the page, or from input that a program sent.
    Unproven(SignAnswer),
}

/// The memory, and the one clock that times both it and the proofs made from
/// it.
struct Tracker {
    clock: SharedClock,
    since: Instant,
    memory: Memory,
}

impl Tracker {
    fn new(clock: SharedClock) -> Self {
        let since = clock.now();
        Tracker { clock, since, memory: Memory::default() }
    }

    /// Milliseconds since the watch started.
    fn ms(&self) -> u64 {
        u64::try_from(self.clock.now().duration_since(self.since).as_millis()).unwrap_or(u64::MAX)
    }

    /// `true` if the event counted as the owner's.
    fn take_in(&mut self, event: Event) -> bool {
        let now = self.ms();
        self.memory.take_in(event, now)
    }

    /// The clock's time at `ms` after the watch started.
    fn at(&self, ms: u64) -> Instant {
        self.since + Duration::from_millis(ms)
    }

    /// A new text is on the sign: what was pressed or clicked before answers
    /// nothing of it.
    fn new_text(&mut self) {
        self.memory.use_key();
        self.memory.forget_click();
    }

    /// An answer given by a hot key: proven if the key was just pressed on a
    /// keyboard. The key is used up either way.
    fn by_key(&mut self, answer: SignAnswer) -> Answered {
        let real = self.memory.key_was_real(self.ms());
        let pressed = self.at(self.memory.key_ms());
        self.memory.use_key();
        if real {
            Answered::Real(RealInput::new(answer, pressed))
        } else {
            Answered::Unproven(answer)
        }
    }

    /// An answer given by a click on the sign, on the area that stands for it.
    /// Starting takes the keys, so a click never proves a start. The click is
    /// used up either way.
    fn by_click(&mut self, answer: SignAnswer, area: Rect) -> Answered {
        let (right, bottom) = (area.x.saturating_add(area.width), area.y.saturating_add(area.height));
        let inside = self.memory.clicked(area.x, area.y, right, bottom, self.ms());
        let pressed = self.at(self.memory.press_ms());
        self.memory.forget_click();
        if inside && answer != SignAnswer::Start {
            Answered::Real(RealInput::new(answer, pressed))
        } else {
            Answered::Unproven(answer)
        }
    }
}

#[cfg(test)]
#[path = "watch_tests.rs"]
mod tests;

/// A stand-in watch for the tests. It reads no keyboard and no mouse.
#[cfg(test)]
pub mod stand_in {
    use super::{Halt, RealInput, SignAnswer, StopKey, Watch};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    #[derive(Debug)]
    pub struct WatchState {
        pub halt: Option<Halt>,
        pub alive: bool,
        pub quiet: Duration,
        pub hands_off: bool,
        /// The owner touches something just as the mark is cleared.
        pub input_at_clear: bool,
        pub stop_key: Option<StopKey>,
        /// How often the watch was told of a tick.
        pub ticks: u32,
    }

    pub struct FakeWatch(pub Mutex<WatchState>);

    /// The owner's input leaves its mark unless one that ends is there.
    fn mark_input(w: &mut WatchState) {
        if w.halt.is_none_or(|h| h.ending().is_none()) {
            w.halt = Some(Halt::OwnerInput);
        }
        w.quiet = Duration::ZERO;
    }

    impl FakeWatch {
        pub fn new() -> Arc<Self> {
            Arc::new(FakeWatch(Mutex::new(WatchState {
                halt: None,
                alive: true,
                quiet: Duration::from_secs(10),
                hands_off: true,
                input_at_clear: false,
                stop_key: Some(StopKey::CtrlAltEsc),
                ticks: 0,
            })))
        }
        pub fn owner_touches(&self) {
            let mut w = self.0.lock().unwrap();
            mark_input(&mut w);
        }
        pub fn set(&self, change: impl FnOnce(&mut WatchState)) {
            change(&mut self.0.lock().unwrap());
        }
        /// The proof that `answer` was given by a real key or click at `at`.
        pub fn real(answer: SignAnswer, at: Instant) -> RealInput {
            RealInput::new(answer, at)
        }
    }

    impl Watch for FakeWatch {
        fn halted(&self) -> Option<Halt> {
            self.0.lock().unwrap().halt
        }
        fn clear_halt(&self) {
            let mut w = self.0.lock().unwrap();
            if w.halt == Some(Halt::OwnerInput) {
                w.halt = None;
            }
            if w.input_at_clear {
                mark_input(&mut w);
            }
        }
        fn alive(&self) -> bool {
            self.0.lock().unwrap().alive
        }
        fn quiet_for(&self) -> Duration {
            self.0.lock().unwrap().quiet
        }
        fn hands_off(&self) -> bool {
            self.0.lock().unwrap().hands_off
        }
        fn stop_key(&self) -> Option<StopKey> {
            self.0.lock().unwrap().stop_key
        }
        fn ticked(&self) {
            self.0.lock().unwrap().ticks += 1;
        }
    }
}
