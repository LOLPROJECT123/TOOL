//! The watch over the owner's own input, and the proof of a real key or click.
//! The proof has a private maker, so only this module and the modules inside it
//! can make one. A real watch belongs here as one of them.

use std::time::Duration;

/// The mark the watch left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Halt {
    OwnerInput,
    StopKey,
    /// The screen was locked, the desktop switched, the computer slept or a
    /// remote session connected.
    System,
}

pub trait Watch {
    fn halted(&self) -> Option<Halt>;
    /// Clears the mark left by the owner's input. A stop stays.
    fn clear_halt(&self);
    /// The watch answered lately.
    fn alive(&self) -> bool;
    /// How long the owner has not touched anything.
    fn quiet_for(&self) -> Duration;
    /// No modifier key and no mouse button is held down.
    fn hands_off(&self) -> bool;
}

/// The proof that an answer on the sign came from a real key or click.
#[derive(Debug)]
pub struct RealInput(());

impl RealInput {
    fn new() -> Self {
        RealInput(())
    }
}

/// A stand-in watch for the tests. It reads no keyboard and no mouse.
#[cfg(test)]
pub mod stand_in {
    use super::{Halt, RealInput, Watch};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[derive(Debug)]
    pub struct WatchState {
        pub halt: Option<Halt>,
        pub alive: bool,
        pub quiet: Duration,
        pub hands_off: bool,
        /// The owner touches something just as the mark is cleared.
        pub input_at_clear: bool,
    }

    pub struct FakeWatch(pub Mutex<WatchState>);

    impl FakeWatch {
        pub fn new() -> Arc<Self> {
            Arc::new(FakeWatch(Mutex::new(WatchState {
                halt: None,
                alive: true,
                quiet: Duration::from_secs(10),
                hands_off: true,
                input_at_clear: false,
            })))
        }
        pub fn owner_touches(&self) {
            let mut w = self.0.lock().unwrap();
            w.halt = Some(Halt::OwnerInput);
            w.quiet = Duration::ZERO;
        }
        pub fn set(&self, change: impl FnOnce(&mut WatchState)) {
            change(&mut self.0.lock().unwrap());
        }
        /// The proof of a real key or click.
        pub fn real() -> Option<RealInput> {
            Some(RealInput::new())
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
                w.halt = Some(Halt::OwnerInput);
                w.quiet = Duration::ZERO;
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
    }
}
