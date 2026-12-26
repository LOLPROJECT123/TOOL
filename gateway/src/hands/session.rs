//! One control session. It lives in memory only, so after a restart there is
//! none.
//!
//! Off → Armed → HandBack → On. From On it is Held (waiting for the owner, or
//! paused), and the only way back into On is a real answer on the sign
//! followed by a hand-back. Any state can go to Off.

use super::cards::Card;
use super::desk::{Clock, Desk, Record, Sign};
use super::gate::Gate;
use super::never::{why_never, why_never_program};
use super::run::{Head, Run};
use super::state::*;
use super::types::*;
use super::watch::{Halt, RealInput, Watch};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use uuid::Uuid;

pub type SharedClock = Arc<dyn Clock + Send + Sync>;
pub type SharedRecord = Arc<dyn Record + Send + Sync>;

pub struct Session {
    clock: SharedClock,
    record: SharedRecord,
    id: Uuid,
    state: State,
    apps: Vec<AppRef>,
    limits: Limits,
    started: Instant,
    acts: u32,
    look: Option<Look>,
    looks: u64,
    /// The steps the owner said no to.
    refused: Vec<String>,
    /// Noes in a row.
    noes: u32,
    unanswered: u32,
    /// The steps running now.
    run: Option<Run>,
    notice: Option<Refusal>,
}

impl Session {
    pub fn new(clock: SharedClock, record: SharedRecord) -> Self {
        let started = clock.now();
        Session {
            clock,
            record,
            id: Uuid::new_v4(),
            state: State::Off,
            apps: Vec::new(),
            limits: Limits::default(),
            started,
            acts: 0,
            look: None,
            looks: 0,
            refused: Vec::new(),
            noes: 0,
            unanswered: 0,
            run: None,
            notice: None,
        }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn is_on(&self) -> bool {
        matches!(self.state, State::On)
    }

    pub fn now(&self) -> Instant {
        self.clock.now()
    }

    /// The last thing the owner was told.
    pub fn notice(&self) -> Option<&Refusal> {
        self.notice.as_ref()
    }

    pub fn newest_look(&self) -> Option<&Look> {
        self.look.as_ref()
    }

    pub(in crate::hands) fn record(&self) -> SharedRecord {
        self.record.clone()
    }

    fn time_up(&self) -> bool {
        self.now().duration_since(self.started) >= self.limits.time
    }

    /// Ends the session if its time is up.
    pub(in crate::hands) fn check_time(&mut self) -> Result<(), Refusal> {
        if self.time_up() {
            self.end(Some(Refusal::TimeUp));
            return Err(Refusal::TimeUp);
        }
        Ok(())
    }

    pub(in crate::hands) fn acts_used_up(&self) -> bool {
        self.acts >= self.limits.acts
    }

    pub(in crate::hands) fn named(&self, app: &AppRef) -> bool {
        self.apps.contains(app)
    }

    /// The gate let `step` through: count it and take it off the list.
    pub(in crate::hands) fn step_let_through(&mut self, step: &Step) {
        self.acts += 1;
        // A step that is not the next of the list may move the cursor or change
        // the screen, so the rest of the list is dropped.
        if self.head(step).is_none() {
            self.run = None;
        } else if let Some(run) = &mut self.run {
            run.used(step);
        }
    }

    pub(in crate::hands) fn app_of(&self, exe: &Path) -> Option<AppRef> {
        self.apps.iter().find(|a| a.exe == exe).cloned()
    }

    /// The running step at the head of the list, if it is exactly `step`.
    pub(in crate::hands) fn head(&self, step: &Step) -> Option<Head<'_>> {
        self.run.as_ref()?.head(step)
    }

    pub(in crate::hands) fn said_no(&self, key: &str) -> bool {
        self.refused.iter().any(|k| k == key)
    }

    /// Remember the refused steps; returns how many noes there were in a row.
    pub(in crate::hands) fn count_no(&mut self, keys: Vec<String>) -> u32 {
        self.refused.extend(keys);
        self.noes += 1;
        self.noes
    }

    pub(in crate::hands) fn forget_noes(&mut self) {
        self.noes = 0;
    }

    pub(in crate::hands) fn open_card_mut(&mut self, id: Uuid) -> Option<&mut Card> {
        match &mut self.state {
            State::Held { pending: Some(Pending::Card(card)), .. } if card.id() == id => Some(card),
            _ => None,
        }
    }

    /// Take the open card out. A card cannot be copied, so this is the one there
    /// is.
    pub(in crate::hands) fn take_card(&mut self) -> Option<Card> {
        let State::Held { pending, .. } = &mut self.state else { return None };
        match pending.take() {
            Some(Pending::Card(card)) => Some(card),
            other => {
                *pending = other;
                None
            }
        }
    }

    /// Take card `id` out of a hand-back that is about to run its steps.
    pub(in crate::hands) fn take_next_card(&mut self, id: Uuid) -> Option<Card> {
        let State::HandBack { next, .. } = &mut self.state else { return None };
        match next.take() {
            Some(Pending::Card(card)) if card.id() == id => Some(card),
            other => {
                *next = other;
                None
            }
        }
    }

    /// A no while steps are running, or about to go on, stops them, whichever
    /// card it names. `false` if there is nothing to stop.
    pub(in crate::hands) fn stop_by_no(&mut self) -> bool {
        let about_to_go_on = matches!(self.state, State::HandBack { next: Some(_), .. });
        if !self.has_next() && !about_to_go_on {
            return false;
        }
        self.hold(Why::OwnerPause, None);
        self.notice = Some(Refusal::StoppedByNo);
        true
    }

    pub(in crate::hands) fn has_next(&self) -> bool {
        self.run.as_ref().is_some_and(|r| !r.is_empty())
    }

    /// The next waiting step, aimed at the newest look.
    pub(in crate::hands) fn aim_next(&mut self) -> Option<Step> {
        self.run.as_mut()?.aim_head(self.look.as_ref()?)
    }

    pub(in crate::hands) fn drop_run(&mut self) {
        self.run = None;
    }

    pub(in crate::hands) fn count_unanswered(&mut self) {
        self.unanswered += 1;
        if self.unanswered >= UNANSWERED_ENDS {
            self.end(Some(Refusal::NoAnswer));
        }
    }

    /// Switch a session on for these running programs. Nothing can act yet.
    pub fn arm(&mut self, apps: Vec<AppRef>, limits: Limits) -> Result<(), Refusal> {
        if !matches!(self.state, State::Off) {
            return Err(Refusal::AlreadyOn);
        }
        for app in &apps {
            let itself = (app.pid == std::process::id()).then_some(Never::Itself);
            if let Some(never) = itself.or_else(|| why_never_program(&app.exe)) {
                return Err(Refusal::Never(never));
            }
        }
        *self = Session::new(self.clock.clone(), self.record.clone());
        self.apps = apps;
        self.limits = Limits { time: limits.time.min(MAX_TIME), acts: limits.acts.min(MAX_ACTS) };
        self.state = State::Armed { since: self.started };
        Ok(())
    }

    /// Look at the named programs' windows. The number is given here, so a
    /// step aimed at an older look can be told apart. The model looks only
    /// while the session is on.
    pub fn look(&mut self, desk: &dyn Desk, who: Asker) -> Result<(), Refusal> {
        match self.state {
            State::On => {}
            State::Held { .. } if who == Asker::Owner => {}
            State::Off => return Err(Refusal::Off),
            _ => return Err(Refusal::Waiting),
        }
        self.check_time()?;
        self.look = None;
        let mut look = desk.look(&self.apps).map_err(|_| Refusal::Changed)?;
        look.windows.retain(|w| self.apps.contains(&w.app) && why_never(w).is_none());
        let windows: Vec<u64> = look.windows.iter().map(|w| w.id).collect();
        look.elements.retain(|e| windows.contains(&e.window));
        self.looks += 1;
        look.number = self.looks;
        self.look = Some(look);
        Ok(())
    }

    /// Wait for the owner. Steps running now are dropped.
    pub(in crate::hands) fn hold(&mut self, why: Why, pending: Option<Pending>) {
        if matches!(self.state, State::Off) {
            return;
        }
        self.run = None;
        self.state = State::Held { why, pending };
    }

    /// Off. The first reason a session ended with stays.
    pub fn end(&mut self, reason: Option<Refusal>) {
        if matches!(self.state, State::Off) {
            return;
        }
        self.state = State::Off;
        self.run = None;
        self.look = None;
        self.notice = reason;
    }

    pub(in crate::hands) fn halted(&mut self, halt: Halt) {
        match halt {
            Halt::OwnerInput => self.owner_input(),
            Halt::StopKey | Halt::System => self.end(None),
        }
    }

    /// The watch saw the owner's input. Only while On does it change anything.
    pub fn owner_input(&mut self) {
        if self.is_on() {
            self.hold(Why::OwnerInput, None);
        }
    }

    pub fn pause(&mut self) {
        // Held with a card or a waiting step, a pause drops it: the owner's
        // pause beats what was still to be answered.
        if matches!(self.state, State::On | State::HandBack { .. } | State::Held { pending: Some(_), .. }) {
            self.hold(Why::OwnerPause, None);
        }
    }

    /// The model asks the owner to do a step themselves.
    pub fn ask_owner(&mut self) {
        if self.is_on() {
            self.hold(Why::AskedOwner, None);
        }
    }

    /// An answer given on the sign. Start, yes and continue need the proof of
    /// a real key or click.
    pub fn on_sign(
        &mut self,
        answer: SignAnswer,
        proof: Option<RealInput>,
        desk: &dyn Desk,
        watch: &dyn Watch,
    ) -> Result<(), Refusal> {
        let needs_hand = matches!(answer, SignAnswer::Start | SignAnswer::Yes(_) | SignAnswer::Continue);
        if needs_hand && proof.is_none() {
            return Err(Refusal::NeedsRealHand);
        }
        if matches!(self.state, State::Off) {
            return Err(Refusal::Off);
        }
        if answer == SignAnswer::End {
            self.end(None);
            return Ok(());
        }
        if let Some(halt @ (Halt::StopKey | Halt::System)) = watch.halted() {
            self.halted(halt);
            return Err(Refusal::Off);
        }
        let problem = if self.time_up() {
            Some(Refusal::TimeUp)
        } else {
            (!watch.alive()).then_some(Refusal::NotSeen)
        };
        if let Some(problem) = problem {
            self.end(Some(problem.clone()));
            return Err(problem);
        }
        let next = match answer {
            SignAnswer::Start => match self.state {
                State::Armed { since } if self.now().duration_since(since) < ARMED_FOR => None,
                State::Armed { .. } => {
                    self.end(None);
                    return Err(Refusal::Off);
                }
                _ => return Err(Refusal::Waiting),
            },
            SignAnswer::Yes(id) => {
                let proof = proof.ok_or(Refusal::NeedsRealHand)?;
                Some(Pending::Card(self.answer_yes(id, proof)?))
            }
            SignAnswer::No(id) => {
                if !self.answer_no(id, proof.is_some())? {
                    return Ok(());
                }
                None
            }
            SignAnswer::Continue => {
                let State::Held { pending, .. } = &mut self.state else { return Err(Refusal::Waiting) };
                if matches!(pending, Some(Pending::Card(_))) {
                    return Err(Refusal::Waiting);
                }
                pending.take()
            }
            SignAnswer::End => return Ok(()),
        };
        self.hand_back(next, desk, watch);
        Ok(())
    }

    /// The window that must be in front before `next` can run.
    fn target_of(next: &Option<Pending>) -> Option<u64> {
        match next {
            Some(Pending::Card(card)) => card.front(),
            Some(Pending::Free(waiting)) => Some(waiting.window),
            None => None,
        }
    }

    fn hand_back(&mut self, next: Option<Pending>, desk: &dyn Desk, watch: &dyn Watch) {
        let target = Self::target_of(&next);
        self.run = None;
        self.notice = None;
        self.state = State::HandBack { since: self.now(), next };
        let Some(window) = target else { return };
        let app = desk.windows().iter().find(|w| w.id == window).map_or_else(
            || app_name(Path::new("")),
            |w| app_name(&w.app.exe),
        );
        let acted = Gate.step(self, desk, watch, &Step::Front { window }).map(|acted| acted.result);
        // The session may have ended on the way; its reason stays as it is.
        if matches!(self.state, State::Off) {
            return;
        }
        let problem = match acted {
            Err(refusal) => refusal,
            Ok(Ok(Done::Front { came: false })) => {
                // The hand-back stays open: the owner clicks the window.
                self.notice = Some(Refusal::ClickToFront(app));
                return;
            }
            Ok(Ok(_)) => return,
            Ok(Err(DeskError::NotSeen)) => {
                self.end(Some(Refusal::NotSeen));
                return;
            }
            Ok(Err(DeskError::OtherDesktop)) => Refusal::OtherDesktop(app),
            Ok(Err(_)) => Refusal::NotInFront(app),
        };
        self.hold(Why::NotInFront, None);
        self.notice = Some(problem);
    }

    /// Time passing: limits, the card's wait and the hand-back.
    pub fn tick(&mut self, desk: &dyn Desk, watch: &dyn Watch) {
        if matches!(self.state, State::Off) {
            return;
        }
        if self.time_up() {
            return self.end(Some(Refusal::TimeUp));
        }
        if !watch.alive() {
            return self.end(Some(Refusal::NotSeen));
        }
        if let Some(halt @ (Halt::StopKey | Halt::System)) = watch.halted() {
            return self.halted(halt);
        }
        let now = self.now();
        match &self.state {
            State::Armed { since } if now.duration_since(*since) >= ARMED_FOR => self.end(None),
            State::Held { pending: Some(Pending::Card(card)), .. }
                if now.duration_since(card.made()) >= CARD_WAITS =>
            {
                self.hold(Why::OwnerPause, None);
                self.notice = Some(Refusal::CardExpired);
            }
            State::On => {
                if let Some(halt) = watch.halted() {
                    self.halted(halt);
                }
            }
            State::HandBack { since, next } => {
                let waited = now.duration_since(*since);
                if waited >= HAND_BACK_LIMIT {
                    return self.hold(Why::HandBackTooLong, None);
                }
                let target = Self::target_of(next);
                let ready = || {
                    waited >= QUIET
                        && watch.quiet_for() >= QUIET
                        && watch.hands_off()
                        && target.is_none_or(|w| desk.front() == Some(w))
                };
                if !ready() {
                    return;
                }
                // Cleared first and then asked once more, so input that comes
                // in between is kept.
                watch.clear_halt();
                if !ready() || watch.halted().is_some() {
                    return;
                }
                self.go_on(desk);
            }
            _ => {}
        }
    }

    /// The end of a hand-back. The only place a session becomes On.
    fn go_on(&mut self, desk: &dyn Desk) {
        let State::HandBack { next, .. } = &mut self.state else { return };
        let next = next.take();
        self.state = State::On;
        self.notice = None;
        match next {
            Some(Pending::Card(card)) => {
                let looked = self.look(desk, Asker::Model);
                // A look can end the session; its reason stays as it is.
                if matches!(self.state, State::Off) {
                    return;
                }
                let now = self.now();
                let run = looked.ok().and_then(|()| Gate.still_fits(card, self.look.as_ref()?, now));
                if run.is_none() {
                    self.notice = Some(Refusal::Changed);
                }
                self.run = run;
            }
            Some(Pending::Free(waiting)) => self.run = Some(Run::free(waiting.step, self.look.as_ref())),
            None => {}
        }
    }

    /// What the sign shows, or `None` when there is no sign.
    pub fn view(&self) -> Option<SignView> {
        let apps = self.apps.iter().map(|a| app_name(&a.exe)).collect::<Vec<_>>().join(", ");
        let mut lines = Vec::new();
        let status = match &self.state {
            State::Off => return None,
            State::Armed { .. } => format!(
                "TOOL will control: {apps}. {} minutes. Press Ctrl+Alt+Enter to start.",
                self.limits.time.as_secs() / 60
            ),
            State::HandBack { .. } => GOES_ON.to_string(),
            State::On => format!("TOOL is controlling {apps}"),
            State::Held { why, pending } => {
                match pending {
                    Some(Pending::Card(card)) => lines.push(card.shown().to_string()),
                    Some(Pending::Free(waiting)) => lines.push(waiting.line.clone()),
                    None => {}
                }
                match why {
                    Why::Card | Why::StepWaiting | Why::AskedOwner | Why::NotInFront => Refusal::Waiting.to_string(),
                    Why::OwnerInput | Why::HandBackTooLong => Refusal::UsingComputer.to_string(),
                    Why::OwnerPause | Why::ThreeNos => "Paused".to_string(),
                }
            }
        };
        lines.extend(self.notice.iter().map(Refusal::to_string));
        Some(SignView { status, lines })
    }

    pub fn draw(&self, sign: &dyn Sign) {
        match self.view() {
            Some(view) => sign.show(&view),
            None => sign.hide(),
        }
    }
}
