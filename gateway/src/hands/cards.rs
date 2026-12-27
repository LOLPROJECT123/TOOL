//! Cards and the one way to ask for steps. A card's fields, and the yes among
//! them, are private to this file.

use super::desk::Desk;
use super::gate::{check_focus, may_touch, presses_or_deletes, resolve, Gate};
use super::never::why_never_program;
use super::rules::{describe, needs_yes, red_step, text_problem, Ask};
use super::run::{Queued, Run, Seen};
use super::session::Session;
use super::state::{Asker, Pending, State, Waiting, Why, CARD_WAITS, HAND_BACK_LIMIT, NOES_PAUSE};
use super::types::*;
use super::watch::RealInput;
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Instant;
use uuid::Uuid;

pub const MAX_STEPS: usize = 8;

/// The first line of a card: who asked for its steps.
pub const ASKED_BY_OWNER: &str = "You asked for this in TOOL's page.";
pub const ASKED_BY_MODEL: &str = "The model asks for this.";

/// What asking led to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// A card with this id waits for yes or no.
    Card(Uuid),
    /// A free step from the page waits for continue.
    Waiting,
}

/// The question the owner is asked: exactly these steps, once. It cannot be
/// copied, so a yes on it is used up with it.
#[derive(Debug, PartialEq, Eq)]
pub struct Card {
    id: Uuid,
    queued: Vec<Queued>,
    shown: String,
    shown_hash: String,
    red: bool,
    made: Instant,
    yes_at: Option<Instant>,
    /// The window of the first step.
    front: Option<u64>,
    read: bool,
    who: Asker,
    /// The session was on when this was asked, not held.
    while_on: bool,
}

impl Card {
    pub fn id(&self) -> Uuid {
        self.id
    }
    pub fn shown(&self) -> &str {
        &self.shown
    }
    /// SHA-256 of `shown`.
    pub fn shown_hash(&self) -> &str {
        &self.shown_hash
    }
    pub fn red(&self) -> bool {
        self.red
    }
    pub fn who(&self) -> Asker {
        self.who
    }
    pub fn made(&self) -> Instant {
        self.made
    }
    pub(in crate::hands) fn front(&self) -> Option<u64> {
        self.front
    }
    fn mark_yes(&mut self, _proof: RealInput, now: Instant) {
        self.yes_at = Some(now);
    }
    /// A card with text to type must be read to its end before a yes.
    fn unread(&self) -> bool {
        !self.read && self.queued.iter().any(|q| matches!(q.step, Step::Type { .. }))
    }
    /// What a "no" to this card refuses: every step that needed the yes.
    fn asked_keys(&self) -> Vec<String> {
        self.queued.iter().filter_map(asked_key).collect()
    }
}

/// What makes a step "the same step" after a no: its words, not the ids of
/// one look.
pub(in crate::hands) fn step_key(step: &Step, kind: Option<Kind>, name: &str, exe: &str) -> String {
    let detail = match step {
        Step::Scroll { dir, .. } => format!("scroll {dir:?}"),
        Step::Open { .. } => "open".into(),
        Step::Tab { .. } => "tab".into(),
        Step::Focus { .. } => "focus".into(),
        Step::Press { .. } => "press".into(),
        Step::Type { text, .. } => format!("type {text}"),
        Step::Select { .. } => "select".into(),
        Step::Key { key, .. } => format!("key {key:?}"),
        Step::Click { at: Spot::Point(p) } => format!("click {} {}", p.x, p.y),
        Step::Click { .. } => "click".into(),
        Step::Front { .. } => "front".into(),
    };
    format!("{exe}\n{kind:?}\n{name}\n{detail}")
}

fn asked_key(queued: &Queued) -> Option<String> {
    let step = &queued.step;
    if let Some(seen) = &queued.seen {
        let element = stub(step, seen.kind, &seen.name);
        if needs_yes(step, Some(&element)) == Ask::Free {
            return None;
        }
        return Some(step_key(step, Some(seen.kind), &seen.name, &program_name(&seen.app.exe)));
    }
    match step.target() {
        Some(Target::Named { exe, kind, name }) => {
            let element = stub(step, *kind, name);
            (needs_yes(step, Some(&element)) != Ask::Free)
                .then(|| step_key(step, Some(*kind), name, &program_name(exe)))
        }
        // Keys and clicks by position, which keep their program.
        _ => queued.app.as_ref().map(|a| step_key(step, None, "", &program_name(&a.exe))),
    }
}

/// Stands for an element that is only known by its description.
fn stub(step: &Step, kind: Kind, name: &str) -> Element {
    Element {
        short: String::new(),
        runtime_id: Vec::new(),
        kind,
        name: name.to_string(),
        automation_id: String::new(),
        enabled: true,
        on_screen: true,
        password: kind == Kind::PasswordField,
        expands_only: matches!(step, Step::Open { .. }) && matches!(kind, Kind::Menu | Kind::TreeItem),
        can: Can { scroll: matches!(step, Step::Scroll { .. }), ..Can::default() },
        rect: Rect { x: 0, y: 0, width: 0, height: 0 },
        window: 0,
    }
}

/// A free step from the page: it waits for the answer on the sign and replaces
/// an older waiting step. Only `Gate::ask` gets here, after its checks of who
/// asks, the state, the time and that the step is free.
fn wait(session: &mut Session, desk: &dyn Desk, step: Step) -> Result<(), Refusal> {
    let (window, element) = resolve(session.newest_look(), desk, &step)?;
    may_touch(session, &window)?;
    if element.as_ref().is_some_and(|e| e.password || e.kind == Kind::PasswordField) {
        return Err(Refusal::Password);
    }
    let line = format!("Next: {}.", describe(&step, element.as_ref(), &app_name(&window.app.exe)));
    let waiting = Waiting { step, window: window.id, line };
    session.hold(Why::StepWaiting, Some(Pending::Free(waiting)));
    Ok(())
}

impl Gate {
    /// The one way to ask for steps. A single free step from the page waits for
    /// continue; everything else is put on a card.
    pub fn ask(
        &self,
        session: &mut Session,
        desk: &dyn Desk,
        who: Asker,
        steps: Vec<Step>,
    ) -> Result<Asked, Refusal> {
        match session.state() {
            State::On => {}
            State::Held { pending, .. } if who == Asker::Owner && !matches!(pending, Some(Pending::Card(_))) => {}
            State::Off => return Err(Refusal::Off),
            _ => return Err(Refusal::Waiting),
        }
        session.check_time()?;
        session.check_ticked()?;
        if steps.is_empty() || steps.len() > MAX_STEPS {
            return Err(Refusal::CardSize);
        }
        if let (Asker::Owner, [step]) = (who, &steps[..]) {
            let free = resolve(session.newest_look(), desk, step)
                .is_ok_and(|(_, element)| needs_yes(step, element.as_ref()) == Ask::Free);
            if free {
                wait(session, desk, step.clone())?;
                return Ok(Asked::Waiting);
            }
        }
        let alone = steps.len() == 1;
        let asked_by = match who {
            Asker::Owner => ASKED_BY_OWNER,
            Asker::Model => ASKED_BY_MODEL,
        };
        let (mut queued, mut lines, mut red, mut front) = (Vec::new(), vec![asked_by.to_string()], false, None);
        for (i, step) in steps.into_iter().enumerate() {
            if let Step::Type { text, .. } = &step {
                text_problem(text).map_or(Ok(()), Err)?;
            }
            let (element, exe, seen, app): (Option<Element>, PathBuf, Option<Seen>, Option<AppRef>) =
                match resolve(session.newest_look(), desk, &step) {
                    Ok((window, element)) => {
                        may_touch(session, &window)?;
                        if i == 0 {
                            front = Some(window.id);
                        }
                        let seen = element.as_ref().filter(|_| matches!(step.target(), Some(Target::Seen { .. })));
                        let seen = seen.map(|e| Seen::new(window.app.clone(), e));
                        // Where a first key goes. A card for a key that presses
                        // or deletes is made only if that can be told now.
                        let element = match &step {
                            Step::Key { .. } if i == 0 && presses_or_deletes(&step) => {
                                Some(check_focus(desk, &window)?)
                            }
                            Step::Key { .. } if i == 0 && desk.front() == Some(window.id) => {
                                desk.focused().filter(|f| f.window == window.id)
                            }
                            _ => element,
                        };
                        (element, window.app.exe.clone(), seen, Some(window.app))
                    }
                    // A later step may be aimed at something that is not there yet.
                    Err(refusal) => match step.target() {
                        Some(Target::Named { exe, kind, name }) if i > 0 => {
                            let app = session.app_of(exe).ok_or(Refusal::NotNamed)?;
                            why_never_program(exe).map_or(Ok(()), |n| Err(Refusal::Never(n)))?;
                            if name.trim().is_empty() || *kind == Kind::Other {
                                return Err(Refusal::OwnCard);
                            }
                            (Some(stub(&step, *kind, name)), exe.clone(), None, Some(app))
                        }
                        _ => return Err(refusal),
                    },
                };
            if element.as_ref().is_some_and(|e| e.password || e.kind == Kind::PasswordField) {
                return Err(Refusal::Password);
            }
            let ask = needs_yes(&step, element.as_ref());
            let is_red = red_step(&step, element.as_ref());
            if ask == Ask::Never {
                return Err(Refusal::CopyPaste);
            }
            if !alone && (ask == Ask::Alone || is_red) {
                return Err(Refusal::OwnCard);
            }
            let is_key = matches!(step, Step::Key { .. });
            // A key is remembered by its words alone, as the gate reads it.
            let (kind, name) = match &element {
                Some(e) if !is_key => (Some(e.kind), e.name.as_str()),
                _ => (None, ""),
            };
            if ask != Ask::Free && session.said_no(&step_key(&step, kind, name, &program_name(&exe))) {
                return Err(Refusal::SaidNo);
            }
            red |= is_red;
            let name_of_app = app_name(&exe);
            lines.push(format!("{}. {name_of_app}: {}", i + 1, describe(&step, element.as_ref(), &name_of_app)));
            let cursor = element.as_ref().filter(|_| is_key).zip(app.as_ref()).map(|(e, a)| Seen::new(a.clone(), e));
            let bound = is_key || matches!(step, Step::Click { at: Spot::Point(_) });
            queued.push(Queued { step, seen, app: app.filter(|_| bound), cursor });
        }
        if red {
            lines.push(NOT_UNDOABLE.to_string());
        }
        let shown = lines.join("\n");
        let shown_hash = Sha256::digest(shown.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
        let id = Uuid::new_v4();
        let made = session.now();
        let while_on = session.is_on();
        let card = Card { id, queued, shown, shown_hash, red, made, yes_at: None, front, read: false, who, while_on };
        session.hold(Why::Card, Some(Pending::Card(card)));
        Ok(Asked::Card(id))
    }

    /// After the hand-back and its new look: the steps with the owner's yes,
    /// aimed at that look, or `None` if something differs from the card or the
    /// yes is older than a hand-back lasts. The card is used up here.
    pub(in crate::hands) fn still_fits(&self, card: Card, look: &Look, now: Instant) -> Option<Run> {
        if now.duration_since(card.yes_at?) >= HAND_BACK_LIMIT {
            return None;
        }
        let mut queue = VecDeque::new();
        for (i, q) in card.queued.iter().enumerate() {
            let step = q.rebound(look)?;
            if i == 0 {
                if let Some(Target::Named { exe, kind, name }) = step.target() {
                    let count = look.elements.iter().filter(|e| {
                        e.kind == *kind
                            && e.name == *name
                            && look.windows.iter().any(|w| w.id == e.window && w.app.exe == *exe)
                    });
                    // "Exactly one" cannot be told from a look that was cut off.
                    if look.cut || count.count() != 1 {
                        return None;
                    }
                }
                if card.front.is_some_and(|f| !look.windows.iter().any(|w| w.id == f)) {
                    return None;
                }
            }
            queue.push_back(Queued { step, ..q.clone() });
        }
        Some(Run::approved(queue))
    }
}

/// The answers to a card.
impl Session {
    /// The sign reports that the card's text was read to its end.
    pub(in crate::hands) fn card_read(&mut self, id: Uuid) {
        if let Some(card) = self.open_card_mut(id) {
            card.read = true;
        }
    }

    /// Mark the yes on the open card and take it out, for the hand-back.
    pub(in crate::hands) fn answer_yes(&mut self, id: Uuid, proof: RealInput) -> Result<Card, Refusal> {
        let now = self.now();
        let card = self.open_card_mut(id).ok_or(Refusal::Waiting)?;
        if now.duration_since(card.made) >= CARD_WAITS {
            self.hold(Why::OwnerPause, None);
            return Err(Refusal::CardExpired);
        }
        if card.unread() {
            return Err(Refusal::UnreadText);
        }
        card.mark_yes(proof, now);
        self.forget_noes();
        self.take_card().ok_or(Refusal::Waiting)
    }

    /// `real` says the answer came from a real key or click. `true` if the
    /// session is to be handed back with nothing to do.
    pub(in crate::hands) fn answer_no(&mut self, id: Uuid, real: bool) -> Result<bool, Refusal> {
        // A no to the card whose steps are about to go on takes the yes back.
        if let Some(card) = self.take_next_card(id) {
            self.count_no(card.asked_keys());
            self.hold(Why::OwnerPause, None);
            return Ok(false);
        }
        if self.stop_by_no() {
            return Ok(false);
        }
        let asked = self.open_card_mut(id).map(|card| (card.asked_keys(), card.while_on));
        let (keys, while_on) = asked.ok_or(Refusal::Waiting)?;
        if self.count_no(keys) >= NOES_PAUSE {
            self.hold(Why::ThreeNos, None);
        } else if real && while_on {
            return Ok(true);
        } else {
            // A no from the page, or to a card asked while the session was held,
            // drops the card and nothing goes on.
            self.hold(Why::OwnerPause, None);
        }
        Ok(false)
    }
}
