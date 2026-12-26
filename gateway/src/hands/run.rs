//! The steps waiting to run, and how each is found again in a newer look.

use super::types::{AppRef, Kind, Look, Step, Target};
use std::collections::VecDeque;

/// The element a step saw, kept to find it again in a newer look.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    app: AppRef,
    runtime_id: Vec<i32>,
    automation_id: String,
    kind: Kind,
    name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Queued {
    step: Step,
    seen: Option<Seen>,
}

impl Queued {
    fn new(step: Step, look: Option<&Look>) -> Queued {
        let seen = look.and_then(|look| {
            let Some(Target::Seen { look: number, el }) = step.target() else { return None };
            let e = look.elements.iter().find(|e| *number == look.number && e.short == *el)?;
            let w = look.windows.iter().find(|w| w.id == e.window)?;
            Some(Seen {
                app: w.app.clone(),
                runtime_id: e.runtime_id.clone(),
                automation_id: e.automation_id.clone(),
                kind: e.kind,
                name: e.name.clone(),
            })
        });
        Queued { step, seen }
    }

    /// The step aimed at the same element in `look`, or `None` if it is not
    /// there exactly once.
    fn rebound(&self, look: &Look) -> Option<Step> {
        let Some(seen) = &self.seen else { return Some(self.step.clone()) };
        let mut found = look.elements.iter().filter(|e| {
            e.runtime_id == seen.runtime_id
                && e.automation_id == seen.automation_id
                && e.kind == seen.kind
                && e.name == seen.name
                && look.windows.iter().any(|w| w.id == e.window && w.app == seen.app)
        });
        let (first, second) = (found.next()?, found.next());
        second.is_none().then(|| {
            self.step.aimed_at(Target::Seen { look: look.number, el: first.short.clone() })
        })
    }
}

/// Steps waiting to run, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    queue: VecDeque<Queued>,
}

impl Run {
    /// One free step, asked in the page.
    pub(in crate::hands) fn free(step: Step, look: Option<&Look>) -> Run {
        Run { queue: VecDeque::from([Queued::new(step, look)]) }
    }

    pub(in crate::hands) fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// The head step has been let through.
    pub(in crate::hands) fn used(&mut self, step: &Step) {
        if self.queue.front().is_some_and(|q| q.step == *step) {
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
