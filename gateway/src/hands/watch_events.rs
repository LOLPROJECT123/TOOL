//! What a system's messages and tick counts say, as events for the watch's
//! memory. Plain code with nothing of one system in it, so it is tested on every
//! platform. The message numbers are those of Windows.

use super::memory::{Event, What};

const KEY_DOWN: u32 = 0x100;
const KEY_UP: u32 = 0x101;
const SYSTEM_KEY_DOWN: u32 = 0x104;
const SYSTEM_KEY_UP: u32 = 0x105;
const POINTER_MOVE: u32 = 0x200;
const LEFT_DOWN: u32 = 0x201;
const LEFT_UP: u32 = 0x202;
const OTHER_DOWN: [u32; 3] = [0x204, 0x207, 0x20B];
const WHEELS: [u32; 2] = [0x20A, 0x20E];

/// A mouse event Windows made from a finger or a pen carries this in its extra
/// number.
const TOUCH_MARK: u64 = 0xFF51_5700;
const TOUCH_MASK: u64 = 0xFFFF_FF00;

/// How far the system's last input may be ahead of what the hooks saw.
const UNSEEN_MS: i32 = 150;

fn from_touch(extra: usize) -> bool {
    extra as u64 & TOUCH_MASK == TOUCH_MARK
}

/// The number TOOL puts on its own input in one session: never zero, and never
/// one that reads as a finger or a pen.
pub fn session_tag(random: u64) -> usize {
    let tag = random as usize | 1;
    if from_touch(tag) {
        tag ^ 0x1000_0000
    } else {
        tag
    }
}

/// An event is TOOL's own only if the system says a program sent it and it
/// carries this session's number.
fn event(injected: bool, extra: usize, tag: usize, what: What) -> Event {
    Event { ours: injected && extra == tag, injected, what }
}

pub fn keyboard(message: u32, injected: bool, extra: usize, tag: usize) -> Option<Event> {
    let what = match message {
        KEY_DOWN | SYSTEM_KEY_DOWN => What::KeyDown,
        KEY_UP | SYSTEM_KEY_UP => What::KeyUp,
        _ => return None,
    };
    Some(event(injected, extra, tag, what))
}

/// A finger or a pen is `Touch`. So is a button other than the left one: it
/// counts as the owner's and proves nothing.
pub fn mouse(message: u32, x: i32, y: i32, injected: bool, extra: usize, tag: usize) -> Option<Event> {
    let what = match message {
        _ if from_touch(extra) => What::Touch,
        POINTER_MOVE => What::Move { x, y },
        LEFT_DOWN => What::ButtonDown { x, y },
        LEFT_UP => What::ButtonUp { x, y },
        m if OTHER_DOWN.contains(&m) => What::Touch,
        m if WHEELS.contains(&m) => What::Wheel,
        _ => return None,
    };
    Some(event(injected, extra, tag, what))
}

/// Whether there was input the hooks did not see, asked at each beat: the
/// system's last input is newer than the last event they saw, twice running.
/// Both are tick counts, which start again from zero now and then.
pub fn went_unseen(runs: &mut u32, system_last: u32, seen_last: u32) -> bool {
    if system_last.wrapping_sub(seen_last) as i32 > UNSEEN_MS {
        *runs = runs.saturating_add(1);
    } else {
        *runs = 0;
    }
    *runs >= 2
}

/// A running watch that has not been told of a tick for this long gives up.
const UNTICKED_MS: u64 = 2000;

pub fn gives_up(since_tick_ms: u64) -> bool {
    since_tick_ms >= UNTICKED_MS
}

/// What an answer by key needs besides the keys being down, kept from the first
/// paint of the text on the sign. A click needs none of it.
#[derive(Default)]
pub struct KeyGate {
    /// Ctrl, Alt, Enter and Backspace were seen up at once.
    rested: bool,
    /// Another program has sent a key. After that the keys may read other than
    /// the owner holds them.
    anothers: bool,
}

impl KeyGate {
    /// A new text was painted.
    pub fn painted(&mut self) {
        *self = Self::default();
    }

    /// A beat after the paint; `all_up` if none of the four is down.
    pub fn beat(&mut self, all_up: bool) {
        self.rested |= all_up;
    }

    pub fn saw(&mut self, event: &Event) {
        let key = matches!(event.what, What::KeyDown | What::KeyUp);
        self.anothers |= key && event.injected && !event.ours;
    }

    /// Whether a key may answer; `held` if its keys are down now.
    pub fn may_answer(&self, held: bool) -> bool {
        held && self.rested && !self.anothers
    }
}

#[cfg(test)]
#[path = "watch_events_tests.rs"]
mod tests;
