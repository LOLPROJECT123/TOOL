//! The states of a session, the answers the sign can give and the limits.

use super::cards::Card;
use super::types::Step;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const ARMED_FOR: Duration = Duration::from_secs(60);
pub const CARD_WAITS: Duration = Duration::from_secs(120);
/// How long after the key or click the proof of it counts.
pub const PROOF_LASTS: Duration = Duration::from_secs(1);
/// A last tick older than this: nothing is looked at, done or gone on with.
pub const TICK_STALE: Duration = Duration::from_millis(500);
pub const NOES_PAUSE: u32 = 3;
pub const QUIET: Duration = Duration::from_millis(1500);
pub const HAND_BACK_LIMIT: Duration = Duration::from_secs(20);
pub const MAX_TIME: Duration = Duration::from_secs(60 * 60);
pub const MAX_ACTS: u32 = 200;
pub const UNANSWERED_ENDS: u32 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub time: Duration,
    pub acts: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { time: Duration::from_secs(15 * 60), acts: 40 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Card,
    ThreeNos,
    StepWaiting,
    OwnerInput,
    OwnerPause,
    AskedOwner,
    NotInFront,
    HandBackTooLong,
}

/// Who asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asker {
    /// Only while the session is on.
    Model,
    /// The owner's page, also while the session is held.
    Owner,
}

/// A free step asked in the page, waiting for the owner to continue. Like the
/// states that hold it, it cannot be copied.
#[derive(Debug, PartialEq, Eq)]
pub struct Waiting {
    pub(in crate::hands) step: Step,
    /// The window that has to be in front first.
    pub(in crate::hands) window: u64,
    /// What the sign says comes next.
    pub(in crate::hands) line: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Pending {
    Card(Card),
    Free(Waiting),
}

#[derive(Debug, PartialEq, Eq)]
pub enum State {
    Off,
    Armed { since: Instant },
    HandBack { since: Instant, next: Option<Pending> },
    On,
    Held { why: Why, pending: Option<Pending> },
}

/// An answer given on the sign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignAnswer {
    Start,
    Yes(Uuid),
    No(Uuid),
    Continue,
    End,
}
