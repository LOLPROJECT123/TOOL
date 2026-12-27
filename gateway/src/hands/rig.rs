//! A session with the stand-in desktop around it, for the tests.

use super::cards::Asked;
use super::fake::*;
use super::gate::Gate;
use super::samples::*;
use super::session::Session;
use super::state::*;
use super::types::*;
use super::watch::stand_in::FakeWatch;
use super::watch::Answered;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

pub fn named(kind: Kind, name: &str) -> Target {
    Target::Named { exe: EXE.into(), kind, name: name.into() }
}

pub struct Rig {
    pub clock: Arc<FakeClock>,
    pub watch: Arc<FakeWatch>,
    pub record: Arc<MemoryRecord>,
    pub desk: FakeDesk,
    pub sign: FakeSign,
    pub s: Session,
}

/// Notepad is named; a calculator that is not is in front.
pub fn rig() -> Rig {
    let (clock, watch) = (FakeClock::new(), FakeWatch::new());
    let record = Arc::new(MemoryRecord::default());
    let desk = FakeDesk::new(watch.clone());
    desk.change(|w| {
        w.windows = vec![window(1, notepad()), window(2, app(200, r"C:\Windows\calc.exe"))];
        w.front = Some(2);
        w.elements = vec![
            element(1, Kind::Button, "Save"),
            element(2, Kind::Menu, "File"),
            element(3, Kind::TextField, "File name"),
            element(4, Kind::PasswordField, "Secret"),
            element(5, Kind::Tab, "Home"),
            element(6, Kind::Button, "Delete"),
            element(7, Kind::Button, ""),
            element(8, Kind::Pane, "Document"),
            element(9, Kind::Button, "Copy"),
        ];
        w.focus = Some(w.elements[2].clone());
    });
    let s = Session::new(clock.clone(), record.clone());
    Rig { clock, watch, record, desk, sign: FakeSign::default(), s }
}

/// A session that is On, with a look taken.
pub fn on() -> Rig {
    let mut r = rig();
    r.s.arm(vec![notepad()], Limits::default()).unwrap();
    r.sign(SignAnswer::Start).unwrap();
    r.go();
    assert_eq!(*r.s.state(), State::On);
    r.look();
    r
}

/// Every state the tests can put a session in.
pub const STATES: [&str; 7] = ["off", "armed", "hand-back", "on", "card", "free", "paused"];

pub fn in_state(name: &str) -> Rig {
    if name == "off" {
        return rig();
    }
    if name == "card" {
        let mut r = on();
        r.card(vec![r.press("Save")]).unwrap();
        return r;
    }
    if name == "armed" {
        let mut r = rig();
        r.s.arm(vec![notepad()], Limits::default()).unwrap();
        return r;
    }
    let mut r = on();
    match name {
        "hand-back" => {
            r.s.pause();
            r.sign(SignAnswer::Continue).unwrap();
        }
        "free" => r.ask(r.open("File")).unwrap(),
        "paused" => r.s.pause(),
        _ => {}
    }
    r
}

impl Rig {
    /// A real answer, given once the sign has shown what there is to answer.
    pub fn sign(&mut self, answer: SignAnswer) -> Result<(), Refusal> {
        self.draw();
        self.clock.advance(Duration::from_millis(1));
        let proof = FakeWatch::real(answer, self.s.now());
        self.answered(Answered::Real(proof))
    }
    pub fn sign_without_hand(&mut self, answer: SignAnswer) -> Result<(), Refusal> {
        self.answered(Answered::Unproven(answer))
    }
    pub fn answered(&mut self, input: Answered) -> Result<(), Refusal> {
        self.s.on_sign(input, &self.desk, &*self.watch, &self.sign)
    }
    pub fn draw(&mut self) {
        self.s.draw(&self.sign, &*self.watch);
    }
    pub fn tick(&mut self) {
        self.s.tick(&self.desk, &*self.watch, &self.sign);
    }
    /// Time passes while the ticks go on, without what a tick would decide.
    pub fn kept_up(&mut self, by: Duration) {
        self.clock.advance(by);
        self.s.stamp();
    }
    /// The owner lets go and the quiet time passes.
    pub fn go(&mut self) {
        self.watch.set(|w| w.quiet = secs(2));
        self.clock.advance(secs(2));
        self.tick();
    }
    pub fn seen(&self, name: &str) -> Target {
        let look = self.s.newest_look().unwrap();
        let e = look.elements.iter().find(|e| e.name == name).unwrap();
        Target::Seen { look: look.number, el: e.short.clone() }
    }
    pub fn press(&self, name: &str) -> Step {
        Step::Press { target: self.seen(name) }
    }
    pub fn open(&self, name: &str) -> Step {
        Step::Open { target: self.seen(name) }
    }
    pub fn scroll(&self) -> Step {
        Step::Scroll { target: self.seen("Document"), dir: Dir::Down }
    }
    /// A look taken from the owner's page.
    pub fn look(&mut self) {
        self.s.look(&self.desk, Asker::Owner).unwrap();
    }
    /// The gate's check and, when it lets the step through, the act.
    pub fn clear(&mut self, step: &Step) -> Result<(), Refusal> {
        Gate.step(&mut self.s, &self.desk, &*self.watch, step).map(|_| ())
    }
    /// One step asked in the page.
    pub fn ask(&mut self, step: Step) -> Result<(), Refusal> {
        match self.request(Asker::Owner, vec![step])? {
            Asked::Waiting => Ok(()),
            Asked::Card(_) => panic!("not a waiting step"),
        }
    }
    /// Steps asked by the model, on a card.
    pub fn card(&mut self, steps: Vec<Step>) -> Result<Uuid, Refusal> {
        match Gate.ask(&mut self.s, &self.desk, Asker::Model, steps)? {
            Asked::Card(id) => Ok(id),
            Asked::Waiting => panic!("no card"),
        }
    }
    pub fn request(&mut self, who: Asker, steps: Vec<Step>) -> Result<Asked, Refusal> {
        Gate.ask(&mut self.s, &self.desk, who, steps)
    }
    /// A card, read to its end, answered yes, and the hand-back run.
    pub fn yes(&mut self, steps: Vec<Step>) -> Uuid {
        let id = self.card(steps).unwrap();
        self.s.card_read(id);
        self.sign(SignAnswer::Yes(id)).unwrap();
        self.go();
        assert_eq!(*self.s.state(), State::On);
        id
    }
    pub fn typing(&self, text: &str) -> Step {
        Step::Type { target: self.seen("File name"), text: text.into() }
    }
    /// A free step asked in the page, continued and handed back: it is next.
    pub fn waiting_next(&mut self, step: Step) {
        self.ask(step).unwrap();
        self.sign(SignAnswer::Continue).unwrap();
        self.go();
        assert_eq!(*self.s.state(), State::On);
    }
    pub fn run(&mut self) -> Option<Result<Done, Refusal>> {
        Gate.run_next(&mut self.s, &self.desk, &*self.watch)
    }
    /// The acts other than bringing a window to the front.
    pub fn did(&self) -> Vec<Step> {
        self.desk.acts().into_iter().filter(|s| !matches!(s, Step::Front { .. })).collect()
    }
    pub fn held(&self) -> Why {
        match self.s.state() {
            State::Held { why, .. } => *why,
            other => panic!("not held: {other:?}"),
        }
    }
}
