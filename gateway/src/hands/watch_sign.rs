//! What the sign offers, where and how large, and which of the system's
//! messages end a session. Plain code with nothing of one system in it, so it is
//! tested on every platform. The message numbers are those of Windows.

use super::{Answered, Halt};
use crate::hands::state::SignAnswer;
use crate::hands::types::{Rect, Refusal, SignView};
use uuid::Uuid;

/// What the sign's window tells the gateway. Only the window makes one.
#[derive(Debug)]
#[cfg_attr(test, allow(dead_code))]
pub enum News {
    /// The whole text of this card has been on the screen.
    Read(Uuid),
    Answer(Answered),
}

const END_SESSION: u32 = 0x16;
const POWER: u32 = 0x218;
const SESSION_CHANGE: u32 = 0x2B1;
/// Going to sleep, and each way of waking from it.
const SLEEP: [usize; 4] = [4, 6, 7, 18];
const LOCKS: usize = 7;
/// The console is taken away, a remote session connects or takes control, or
/// the user signs out.
const TAKEN_OVER: [usize; 4] = [2, 3, 6, 9];

/// The watch beats every 100 ms; a gap of this long means the computer slept.
const SLEPT_GAP_MS: u64 = 3_000;

/// The mark a message to the sign's window leaves, if it ends the session.
pub fn system_halt(message: u32, wparam: usize) -> Option<Halt> {
    match message {
        SESSION_CHANGE if wparam == LOCKS => Some(Halt::Locked),
        SESSION_CHANGE if TAKEN_OVER.contains(&wparam) => Some(Halt::Switched),
        POWER if SLEEP.contains(&wparam) => Some(Halt::Slept),
        // Windows is closing: nothing goes on after that.
        END_SESSION if wparam != 0 => Some(Halt::Switched),
        _ => None,
    }
}

/// Touch and pen may not reach the hooks, so without their reports a session
/// does not start: what cannot be seen is not taken to be absent.
pub fn touch_watched(reported: bool) -> Result<(), Refusal> {
    reported.then_some(()).ok_or(Refusal::NoTouchReports)
}

pub fn slept(gap_ms: u64) -> bool {
    gap_ms >= SLEPT_GAP_MS
}

/// The mark that holds once `new` has come. The first one stays, except that a
/// lock or sleep takes the place of a switched screen: Windows switches the
/// screen on the way to both.
pub fn holds(held: Option<Halt>, new: Halt) -> Halt {
    match held {
        None => new,
        Some(Halt::Switched) if matches!(new, Halt::Locked | Halt::Slept) => new,
        Some(held) => held,
    }
}

pub const WIDTH: i32 = 720;
pub const MARGIN: i32 = 12;
pub const FONT_HEIGHT: i32 = 18;
const BUTTON_WIDTH: i32 = 220;
const BUTTON_HEIGHT: i32 = 36;
/// Dots per inch at a scaling of 100 %.
const PLAIN_DPI: u32 = 96;

/// A length for a screen of `dpi` dots per inch; 0 reads as not scaled.
pub fn scaled(length: i32, dpi: u32) -> i32 {
    let dpi = if dpi == 0 { PLAIN_DPI } else { dpi };
    (i64::from(length) * i64::from(dpi) / i64::from(PLAIN_DPI)) as i32
}

/// What a window `height` high leaves for the text, above the buttons.
pub fn room(height: i32, dpi: u32) -> i32 {
    height - scaled(BUTTON_HEIGHT, dpi) - 3 * scaled(MARGIN, dpi)
}

/// How high the sign is: what its text and buttons need, and at most two fifths
/// of the screen.
pub fn height(text: i32, screen: i32, dpi: u32) -> i32 {
    text.saturating_add(scaled(BUTTON_HEIGHT, dpi) + 3 * scaled(MARGIN, dpi)).min(screen * 2 / 5)
}

/// One painted answer, and where in the window it is.
#[derive(Debug, Clone)]
pub struct Button {
    pub answer: SignAnswer,
    /// Only the window reads it.
    #[cfg_attr(test, allow(dead_code))]
    pub label: &'static str,
    pub area: Rect,
}

/// The buttons along the bottom of a window `height` high. `whole` says that
/// all of the text is on the screen; a card cannot be said yes to without.
pub fn buttons(view: &SignView, height: i32, whole: bool, dpi: u32) -> Vec<Button> {
    let yes = view.yes.filter(|answer| whole || !matches!(answer, SignAnswer::Yes(_)));
    let offered = [yes, view.no, Some(SignAnswer::End)];
    let (margin, width, high) = (scaled(MARGIN, dpi), scaled(BUTTON_WIDTH, dpi), scaled(BUTTON_HEIGHT, dpi));
    offered
        .into_iter()
        .zip(0..)
        .filter_map(|(answer, place)| {
            let answer = answer?;
            let label = match answer {
                SignAnswer::Start => "Start (Ctrl+Alt+Enter)",
                SignAnswer::Yes(_) => "Yes (Ctrl+Alt+Enter)",
                SignAnswer::Continue => "Continue (Ctrl+Alt+Enter)",
                SignAnswer::No(_) => "No (Ctrl+Alt+Backspace)",
                SignAnswer::End => "End",
            };
            let x = margin + place * (width + margin);
            let y = height - high - margin;
            Some(Button { answer, label, area: Rect { x, y, width, height: high } })
        })
        .collect()
}

/// The button at a place in the window.
pub fn button_at(buttons: &[Button], x: i32, y: i32) -> Option<&Button> {
    buttons.iter().find(|b| {
        let a = &b.area;
        (a.x..a.x + a.width).contains(&x) && (a.y..a.y + a.height).contains(&y)
    })
}

#[cfg(test)]
#[path = "watch_sign_tests.rs"]
mod tests;
