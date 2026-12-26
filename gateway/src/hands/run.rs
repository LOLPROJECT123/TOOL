//! The steps waiting to run, and how each is found again in a newer look.

use super::types::{AppRef, Element, Kind, Look, Step, Target};
use std::collections::VecDeque;

/// An element as a step saw it, kept to find it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::hands) struct Seen {
    pub app: AppRef,
    runtime_id: Vec<i32>,
    automation_id: String,
    pub kind: Kind,
    pub name: String,
}

impl Seen {
    pub(in crate::hands) fn new(app: AppRef, e: &Element) -> Seen {
        Seen {
            app,
            runtime_id: e.runtime_id.clone(),
            automation_id: e.automation_id.clone(),
            kind: e.kind,
            name: e.name.clone(),
        }
    }

    pub(in crate::hands) fn is(&self, e: &Element) -> bool {
        e.runtime_id == self.runtime_id
            && e.automation_id == self.automation_id
            && e.kind == self.kind
            && e.name == self.name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::hands) struct Queued {
    pub step: Step,
    /// The element of a step aimed at one look.
    pub seen: Option<Seen>,
    /// For keys and clicks by position: the program they were asked for.
    pub app: Option<AppRef>,
    /// For a key: where the cursor was, as the card named it.
    pub cursor: Option<Seen>,
}

impl Queued {
    /// The step aimed at the same element in `look`, or `None` if it is not
    /// there exactly once.
    pub(in crate::hands) fn rebound(&self, look: &Look) -> Option<Step> {
        let Some(seen) = &self.seen else { return Some(self.step.clone()) };
        let mut found = look
            .elements
            .iter()
            .filter(|e| seen.is(e) && look.windows.iter().any(|w| w.id == e.window && w.app == seen.app));
        let (first, second) = (found.next()?, found.next());
        second.is_none().then(|| self.step.aimed_at(Target::Seen { look: look.number, el: first.short.clone() }))
    }
}

/// Steps waiting to run, in order. A run can carry the owner's yes, so it
/// cannot be copied.
#[derive(Debug, PartialEq, Eq)]
pub struct Run {
    queue: VecDeque<Queued>,
    /// The owner answered a card with exactly these steps.
    yes: bool,
    /// The card held this one step only.
    alone: bool,
}

/// What is known about the step at the head of a run.
#[derive(Debug, Clone, Copy)]
pub(in crate::hands) struct Head<'a> {
    pub app: Option<&'a AppRef>,
    pub cursor: Option<&'a Seen>,
    pub yes: bool,
    pub alone: bool,
}

impl Run {
    /// One free step, asked in the page. It carries no yes.
    pub(in crate::hands) fn free(step: Step, look: Option<&Look>) -> Run {
        let seen = look.and_then(|look| {
            let Some(Target::Seen { look: number, el }) = step.target() else { return None };
            let e = look.elements.iter().find(|e| *number == look.number && e.short == *el)?;
            let w = look.windows.iter().find(|w| w.id == e.window)?;
            Some(Seen::new(w.app.clone(), e))
        });
        let queued = Queued { step, seen, app: None, cursor: None };
        Run { queue: VecDeque::from([queued]), yes: false, alone: true }
    }

    /// The steps of a card the owner said yes to.
    pub(in crate::hands) fn approved(queue: VecDeque<Queued>) -> Run {
        let alone = queue.len() == 1;
        Run { queue, yes: true, alone }
    }

    pub(in crate::hands) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// The head of the run, if it is exactly `step`.
    pub(in crate::hands) fn head(&self, step: &Step) -> Option<Head<'_>> {
        let q = self.queue.front().filter(|q| q.step == *step)?;
        Some(Head { app: q.app.as_ref(), cursor: q.cursor.as_ref(), yes: self.yes, alone: self.alone })
    }

    /// The head step has been let through, and its yes with it.
    pub(in crate::hands) fn used(&mut self, step: &Step) {
        if self.head(step).is_some() {
            self.queue.pop_front();
        }
    }

    /// Aim the head step at the same element in `look` and return it.
    pub(in crate::hands) fn aim_head(&mut self, look: &Look) -> Option<Step> {
        let head = self.queue.front_mut()?;
        head.step = head.rebound(look)?;
        Some(head.step.clone())
    }
}
