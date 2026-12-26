//! What the rules need from the computer: the desktop, the sign, a clock and
//! the record of what is done. The rules only know these traits. No real
//! implementation exists yet, so nothing is read or controlled.

use super::gate::Cleared;
use super::types::{AppRef, DeskError, Done, Element, Kind, Look, Point, SignView, WindowRef};
use std::time::{Instant, SystemTime};
use uuid::Uuid;

pub trait Desk {
    /// Every window, with `WindowRef::ours` filled in.
    fn windows(&self) -> Vec<WindowRef>;
    fn look(&self, apps: &[AppRef]) -> Result<Look, DeskError>;
    /// The same element, asked again now.
    fn fresh(&self, element: &Element) -> Result<Element, DeskError>;
    /// The window Windows reports on top at a point.
    fn top_at(&self, point: Point) -> Option<u64>;
    /// The window in front.
    fn front(&self) -> Option<u64>;
    /// The element a key would go to, or `None` if that cannot be told.
    fn focused(&self) -> Option<Element>;
    fn answering(&self, window: u64) -> bool;
    /// Do one cleared step. An implementation refuses when the watch holds a
    /// mark or is silent, checks the window, its program, the element and its
    /// place once more, and never repeats an act.
    fn act(&self, cleared: Cleared) -> Result<Done, DeskError>;
}

pub trait Sign {
    /// Shows this; `true` once it is on the screen. The same view asked again
    /// stays `true` and needs no new painting. A changed view is `false` until
    /// it is painted, and `up` stays `true` meanwhile. A part that changes by
    /// itself, such as the minutes left, is not part of what is compared.
    fn show(&self, view: &SignView) -> bool;
    fn hide(&self);
    /// Whether the sign can be seen.
    fn up(&self) -> bool;
}

pub trait Clock {
    fn now(&self) -> Instant;
}

/// Who let a step happen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decided {
    /// The owner said yes on the sign.
    OwnerYes,
    /// A step that is free by the rules.
    FreeStep,
}

/// What is written down about one step, before it is done. It never holds a
/// look, a window title or anything from a password field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepRecord {
    pub id: Uuid,
    pub session: Uuid,
    pub at: SystemTime,
    /// The program's file name.
    pub program: String,
    /// The kind of step, such as "press".
    pub step: &'static str,
    /// Kind and name of the element (for a key, the one with the cursor), the
    /// name as a card shows it, cut at 80 characters.
    pub element: Option<(Kind, String)>,
    /// The text to type, as approved.
    pub text: Option<String>,
    pub decided: Decided,
}

/// How a written step ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    Unconfirmed,
    NotDone,
}

pub trait Record {
    /// Write a step down before it is done. If this fails, it is not done.
    fn before(&self, step: &StepRecord) -> Result<(), ()>;
    /// Complete the row with how it ended. If this fails, the session ends.
    fn after(&self, id: Uuid, outcome: Outcome) -> Result<(), ()>;
}
