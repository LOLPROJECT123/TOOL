//! The only maker of `Cleared`, which a `Desk` needs for every act, and the
//! one place an act is handed to the desktop.

use super::cards::step_key;
use super::desk::{Decided, Desk, Outcome, StepRecord};
use super::never::why_never;
use super::rules::{needs_yes, shown_name, text_problem, Ask};
use super::run::Head;
use super::session::Session;
use super::state::{Asker, State, Why};
use super::types::*;
use super::watch::{Halt, Watch};
use std::time::SystemTime;
use uuid::Uuid;

const RECORDED_NAME: usize = 80;

/// One checked act. Made only by `Gate::clear`.
#[derive(Debug)]
pub struct Cleared {
    step: Step,
    element: Option<Element>,
    window: WindowRef,
    /// The row written for this act.
    record: Uuid,
    _private: (),
}

impl Cleared {
    pub(in crate::hands) fn step(&self) -> &Step {
        &self.step
    }
    pub(in crate::hands) fn element(&self) -> Option<&Element> {
        self.element.as_ref()
    }
    pub(in crate::hands) fn window(&self) -> &WindowRef {
        &self.window
    }
}

/// What one step let through led to.
pub(in crate::hands) struct Acted {
    /// The name of the program acted on.
    pub app: String,
    pub result: Result<Done, DeskError>,
}

/// Hand a cleared act to the desktop and complete its row.
fn perform(session: &mut Session, desk: &dyn Desk, cleared: Cleared) -> Result<Done, DeskError> {
    let row = cleared.record;
    let result = desk.act(cleared);
    let outcome = match result {
        Ok(Done::Did | Done::Front { came: true }) => Outcome::Done,
        Ok(Done::Unconfirmed) => Outcome::Unconfirmed,
        Ok(Done::Front { came: false }) | Err(_) => Outcome::NotDone,
    };
    if session.record().after(row, outcome).is_err() {
        session.end(Some(Refusal::RecordIncomplete));
    }
    result
}

fn window_now(desk: &dyn Desk, id: u64) -> Result<WindowRef, Refusal> {
    desk.windows().into_iter().find(|w| w.id == id).ok_or(Refusal::Changed)
}

/// The window and element a step is aimed at, from the newest look and the
/// desktop as it is now.
pub(in crate::hands) fn resolve(
    look: Option<&Look>,
    desk: &dyn Desk,
    step: &Step,
) -> Result<(WindowRef, Option<Element>), Refusal> {
    let window = match step {
        Step::Front { window } | Step::Key { window, .. } => Some(*window),
        Step::Click { at: Spot::Point(p) } => desk.top_at(*p),
        _ => None,
    };
    let Some(target) = step.target() else {
        return Ok((window_now(desk, window.ok_or(Refusal::Changed)?)?, None));
    };
    let look = match (look, target) {
        (Some(l), _) => l,
        (None, Target::Seen { .. }) => return Err(Refusal::StaleLook),
        (None, Target::Named { .. }) => return Err(Refusal::Changed),
    };
    let app_of = |id: u64| look.windows.iter().find(|w| w.id == id).map(|w| &w.app);
    let element = match target {
        Target::Seen { look: number, el } => {
            if *number != look.number {
                return Err(Refusal::StaleLook);
            }
            look.elements.iter().find(|e| e.short == *el).ok_or(Refusal::Changed)?
        }
        Target::Named { exe, kind, name } => {
            // "Exactly one" cannot be told from a look that was cut off.
            if look.cut {
                return Err(Refusal::Changed);
            }
            let mut found = look.elements.iter().filter(|e| {
                e.kind == *kind && e.name == *name && app_of(e.window).is_some_and(|a| a.exe == *exe)
            });
            match (found.next(), found.next()) {
                (Some(only), None) => only,
                _ => return Err(Refusal::Changed),
            }
        }
    };
    let window = window_now(desk, element.window)?;
    if app_of(element.window) != Some(&window.app) {
        return Err(Refusal::Changed);
    }
    Ok((window, Some(element.clone())))
}

pub(in crate::hands) fn may_touch(session: &Session, window: &WindowRef) -> Result<(), Refusal> {
    if !session.named(&window.app) {
        return Err(Refusal::NotNamed);
    }
    why_never(window).map_or(Ok(()), |never| Err(Refusal::Never(never)))
}

/// Enter, Space and Delete act on whatever has the cursor.
pub(in crate::hands) fn presses_or_deletes(step: &Step) -> bool {
    matches!(step, Step::Key { key: Key::Enter | Key::Space | Key::Delete, .. })
}

/// Whether the running step's yes is enough for `ask`. A key that presses or
/// deletes also needs the place its card named.
pub(in crate::hands) fn yes_covers(step: &Step, ask: Ask, head: Option<Head<'_>>) -> bool {
    head.is_some_and(|h| h.yes && (ask != Ask::Alone || h.alone) && (!presses_or_deletes(step) || h.cursor.is_some()))
}

/// A key goes to whatever has the cursor, so that has to be known, be no
/// password field and be in the window the key is for, and that window has to
/// be in front. Returns the element with the cursor.
pub(in crate::hands) fn check_focus(desk: &dyn Desk, window: &WindowRef) -> Result<Element, Refusal> {
    let focused = desk.focused().ok_or(Refusal::FocusUnknown)?;
    if focused.password || focused.kind == Kind::PasswordField {
        return Err(Refusal::Password);
    }
    if focused.window != window.id {
        return Err(Refusal::FocusElsewhere(app_name(&window.app.exe)));
    }
    if desk.front() != Some(window.id) {
        return Err(Refusal::NotInFront(app_name(&window.app.exe)));
    }
    Ok(focused)
}

fn step_word(step: &Step) -> &'static str {
    match step {
        Step::Front { .. } => "front",
        Step::Scroll { .. } => "scroll",
        Step::Open { .. } => "open",
        Step::Tab { .. } => "tab",
        Step::Focus { .. } => "focus",
        Step::Press { .. } => "press",
        Step::Type { .. } => "type",
        Step::Select { .. } => "select",
        Step::Key { .. } => "key",
        Step::Click { .. } => "click",
    }
}

pub struct Gate;

impl Gate {
    /// The full check, then the one act, with nothing in between: a cleared act
    /// does not leave this file except to the desktop.
    pub(in crate::hands) fn step(
        &self,
        session: &mut Session,
        desk: &dyn Desk,
        watch: &dyn Watch,
        step: &Step,
    ) -> Result<Acted, Refusal> {
        let cleared = self.clear(session, desk, watch, step)?;
        let app = app_name(&cleared.window.app.exe);
        let result = perform(session, desk, cleared);
        // After an act that failed, what is left of a list is not done either.
        if matches!(result, Err(_) | Ok(Done::Front { came: false })) {
            session.drop_run();
        }
        Ok(Acted { app, result })
    }

    fn clear(
        &self,
        session: &mut Session,
        desk: &dyn Desk,
        watch: &dyn Watch,
        step: &Step,
    ) -> Result<Cleared, Refusal> {
        // Bringing the next target to the front is the one act of a hand-back,
        // done while the owner's hand may still be moving.
        let front_in_hand_back = match session.state() {
            State::On => false,
            State::HandBack { .. } if matches!(step, Step::Front { .. }) => true,
            State::Off => return Err(Refusal::Off),
            _ => return Err(Refusal::Waiting),
        };
        // A stop, a lock or sleep is the reason, whatever else is wrong.
        if let Some(halt) = watch.halted().filter(|h| h.ending().is_some()) {
            session.halted(halt);
            return Err(Refusal::Off);
        }
        session.check_time()?;
        session.check_ticked()?;
        if session.acts_used_up() {
            session.end(Some(Refusal::StepLimit));
            return Err(Refusal::StepLimit);
        }
        if !watch.alive() {
            session.end(Some(Refusal::NotSeen));
            return Err(Refusal::NotSeen);
        }
        if !front_in_hand_back && watch.halted() == Some(Halt::OwnerInput) {
            return Err(Refusal::UsingComputer);
        }
        let (window, element) = resolve(session.newest_look(), desk, step)?;
        may_touch(session, &window)?;
        if !desk.answering(window.id) {
            return Err(Refusal::NotAnswering(app_name(&window.app.exe)));
        }
        if let Some(seen) = &element {
            let fresh = desk.fresh(seen).map_err(|_| Refusal::Changed)?;
            if fresh != *seen || !seen.enabled || !seen.on_screen {
                return Err(Refusal::Changed);
            }
            if seen.password || seen.kind == Kind::PasswordField {
                return Err(Refusal::Password);
            }
        }
        if let Step::Type { text, .. } = step {
            text_problem(text).map_or(Ok(()), Err)?;
        }
        if let Some(e) = &element {
            if desk.top_at(e.rect.centre()) != Some(window.id) {
                return Err(Refusal::Covered);
            }
        }
        let focused = match step {
            Step::Key { .. } => Some(check_focus(desk, &window)?),
            _ => None,
        };
        let kind = element.as_ref().map(|e| e.kind);
        let name = element.as_ref().map_or("", |e| e.name.as_str());
        if session.said_no(&step_key(step, kind, name, &program_name(&window.app.exe))) {
            return Err(Refusal::SaidNo);
        }
        let ask = needs_yes(step, element.as_ref().or(focused.as_ref()));
        if ask == Ask::Never {
            return Err(Refusal::CopyPaste);
        }
        let head = session.head(step);
        if head.is_some_and(|h| h.app.is_some_and(|a| *a != window.app)) {
            return Err(Refusal::NotInFront(app_name(&window.app.exe)));
        }
        if let Some(named) = head.and_then(|h| h.cursor) {
            if !focused.as_ref().is_some_and(|f| named.is(f)) {
                return Err(Refusal::Changed);
            }
        }
        if ask != Ask::Free && !yes_covers(step, ask, head) {
            return Err(Refusal::NeedsYes);
        }
        // The last thing before the act is let through: write it down.
        let row = StepRecord {
            id: Uuid::new_v4(),
            session: session.id(),
            at: SystemTime::now(),
            program: format!("{}.exe", program_name(&window.app.exe)),
            step: step_word(step),
            // For a key, the element with the cursor.
            element: element
                .as_ref()
                .or(focused.as_ref())
                .map(|e| {
                    (
                        e.kind,
                        shown_name(&crate::sandbox::redact_persisted(&e.name))
                            .chars()
                            .take(RECORDED_NAME)
                            .collect(),
                    )
                }),
            text: match step {
                Step::Type { text, .. } => Some(text.clone()),
                _ => None,
            },
            decided: if ask == Ask::Free { Decided::FreeStep } else { Decided::OwnerYes },
        };
        session.record().before(&row).map_err(|()| Refusal::NotRecorded)?;
        session.step_let_through(step);
        Ok(Cleared { step: step.clone(), element, window, record: row.id, _private: () })
    }

    /// Run the next waiting step: a new look, the full check, one act. A step
    /// that does not fit is dropped. `None` if nothing is waiting.
    pub fn run_next(
        &self,
        session: &mut Session,
        desk: &dyn Desk,
        watch: &dyn Watch,
    ) -> Option<Result<Done, Refusal>> {
        if !session.is_on() || !session.has_next() {
            return None;
        }
        if let Some(halt) = watch.halted() {
            session.halted(halt);
            return Some(Err(match halt {
                Halt::OwnerInput => Refusal::UsingComputer,
                _ => Refusal::Off,
            }));
        }
        let acted = self.next_step(session, desk).and_then(|step| self.step(session, desk, watch, &step));
        let Acted { app, result } = match acted {
            Ok(acted) => acted,
            Err(refusal) => {
                session.drop_run();
                if matches!(refusal, Refusal::Covered | Refusal::NotInFront(_)) && session.is_on() {
                    session.hold(Why::NotInFront, None);
                }
                return Some(Err(refusal));
            }
        };
        let outcome = match result {
            Ok(Done::Unconfirmed) => {
                session.count_unanswered();
                Ok(Done::Unconfirmed)
            }
            Ok(Done::Front { came: false }) => {
                session.hold(Why::NotInFront, None);
                Err(Refusal::ClickToFront(app))
            }
            Ok(done) => Ok(done),
            Err(error) => Err(match error {
                DeskError::NotSeen => {
                    session.end(Some(Refusal::NotSeen));
                    Refusal::NotSeen
                }
                DeskError::NotInFront => {
                    session.hold(Why::NotInFront, None);
                    Refusal::NotInFront(app)
                }
                DeskError::Covered => {
                    session.hold(Why::NotInFront, None);
                    Refusal::Covered
                }
                DeskError::OtherDesktop => {
                    session.hold(Why::NotInFront, None);
                    Refusal::OtherDesktop(app)
                }
                DeskError::NotAnswering => Refusal::NotAnswering(app),
                DeskError::Gone | DeskError::Changed => Refusal::Changed,
            }),
        };
        if let Some(halt) = watch.halted() {
            session.halted(halt);
        }
        Some(outcome)
    }

    /// Take a new look and aim the next waiting step at it.
    fn next_step(&self, session: &mut Session, desk: &dyn Desk) -> Result<Step, Refusal> {
        session.look(desk, Asker::Model)?;
        session.aim_next().ok_or(Refusal::Changed)
    }
}
